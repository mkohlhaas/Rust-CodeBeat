use crate::events::{EventKind, ScheduledEvent};
use crate::host::{AudioThreadGuard, CodebeatHost, CodebeatHostShared, ProcessCallGuard};
use crate::mixer::TrackMixer;
use crate::types::{AudioBuffers, AudioError, HostProfile, NegotiatedNoteDialect, PortLayout};
use clack_common::events::event_types::{MidiEvent, NoteOffEvent, NoteOnEvent, ParamValueEvent};
use clack_extensions::params::PluginParams;
use clack_host::prelude::*;

/// Negotiated note input port used for note dispatch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoteInputConfig {
    pub port_index: u16,
    pub dialect: NegotiatedNoteDialect,
}

/// One started CLAP instance. Object-safe; one per track.
pub trait PluginProcessor: Send {
    /// Process one block. Events carry exact block-relative CLAP `time` offsets.
    fn process_block(
        &mut self,
        block_start: u64,
        n_frames: usize,
        events: &[ScheduledEvent],
        audio: &mut AudioBuffers,
    ) -> Result<(), AudioError>;

    /// Measured behaviour of this instance (see "Quantization profile").
    fn profile(&self) -> HostProfile;

    /// Declared port layout, used for buffer allocation.
    fn port_layout(&self) -> PortLayout;

    /// Updates the track mixer applied during the mix stage.
    fn set_mixer(&mut self, mixer: TrackMixer);

    /// Returns the current track mixer.
    fn mixer(&self) -> TrackMixer;
}

/// A started CLAP plugin plus all host-owned buffers it needs.
pub struct ClapPluginProcessor {
    audio_processor: PluginAudioProcessor<CodebeatHost>,
    layout: PortLayout,
    main_output_index: usize,
    note_input: Option<NoteInputConfig>,
    input_audio_ports: Vec<Vec<Vec<f32>>>,
    output_audio_ports: Vec<Vec<Vec<f32>>>,
    clap_input_ports: AudioPorts,
    clap_output_ports: AudioPorts,
    input_events: EventBuffer,
    output_events: EventBuffer,
    max_frames: usize,
    profile: HostProfile,
    mixer: TrackMixer,
    shared: CodebeatHostShared,
}

impl ClapPluginProcessor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        stopped: StoppedPluginAudioProcessor<CodebeatHost>,
        layout: PortLayout,
        main_output_index: usize,
        note_input: Option<NoteInputConfig>,
        max_frames: usize,
        profile: HostProfile,
        mixer: TrackMixer,
        shared: CodebeatHostShared,
    ) -> Self {
        let input_audio_ports = layout
            .audio_inputs
            .iter()
            .map(|port| {
                (0..port.channel_count as usize)
                    .map(|_| vec![0.0f32; max_frames])
                    .collect()
            })
            .collect::<Vec<Vec<Vec<f32>>>>();
        let output_audio_ports = layout
            .audio_outputs
            .iter()
            .map(|port| {
                (0..port.channel_count as usize)
                    .map(|_| vec![0.0f32; max_frames])
                    .collect()
            })
            .collect::<Vec<Vec<Vec<f32>>>>();

        let input_channel_count: usize = input_audio_ports.iter().map(Vec::len).sum();
        let output_channel_count: usize = output_audio_ports.iter().map(Vec::len).sum();

        let clap_input_ports =
            AudioPorts::with_capacity(input_channel_count, layout.audio_inputs.len());
        let clap_output_ports =
            AudioPorts::with_capacity(output_channel_count, layout.audio_outputs.len());

        Self {
            audio_processor: PluginAudioProcessor::Stopped(stopped),
            layout,
            main_output_index,
            note_input,
            input_audio_ports,
            output_audio_ports,
            clap_input_ports,
            clap_output_ports,
            input_events: EventBuffer::with_capacity(64),
            output_events: EventBuffer::with_capacity(64),
            max_frames,
            profile,
            mixer,
            shared,
        }
    }

    pub(crate) fn stop(self) -> StoppedPluginAudioProcessor<CodebeatHost> {
        let _audio_thread_guard = AudioThreadGuard::enter();
        match self.audio_processor {
            PluginAudioProcessor::Started(started) => started.stop_processing(),
            PluginAudioProcessor::Stopped(stopped) => stopped,
        }
    }

    /// Stops processing while still on the audio thread.
    ///
    /// Calling this before the JACK callback is torn down keeps
    /// `clap_plugin.stop_processing` on the audio thread as CLAP requires.
    pub fn stop_processing(&mut self) {
        if self.audio_processor.is_started() {
            let _audio_thread_guard = AudioThreadGuard::enter();
            let _ = self.audio_processor.stop_processing();
        }
    }
}

impl PluginProcessor for ClapPluginProcessor {
    fn process_block(
        &mut self,
        block_start: u64,
        n_frames: usize,
        events: &[ScheduledEvent],
        audio: &mut AudioBuffers,
    ) -> Result<(), AudioError> {
        if n_frames > self.max_frames {
            return Err(AudioError::FramesExceedCapacity {
                requested: n_frames,
                capacity: self.max_frames,
            });
        }
        if n_frames == 0 {
            return Ok(());
        }

        let _audio_thread_guard = AudioThreadGuard::enter();

        let Self {
            audio_processor,
            layout: _,
            main_output_index,
            note_input,
            input_audio_ports,
            output_audio_ports,
            clap_input_ports,
            clap_output_ports,
            input_events,
            output_events,
            max_frames: _,
            profile: _,
            mixer,
            shared,
        } = self;
        let note_input = *note_input;

        // CLAP requires start_processing to happen on the audio thread. The
        // session only activates the plugin on the main thread; processing is
        // started lazily here on the first block.
        if !audio_processor.is_started() {
            audio_processor.start_processing().map_err(|_| {
                AudioError::ProcessingFailed("failed to start processing".to_string())
            })?;
        }

        // Service a pending params.flush request from the plugin before
        // processing event changes for this block.
        if shared.take_params_flush_requested() {
            input_events.clear();
            output_events.clear();
            let input_events_view = input_events.as_input();
            let mut output_events_view = output_events.as_output();
            if let Ok(started) = audio_processor.as_started_mut() {
                let mut handle = started.plugin_handle();
                let params = handle.get_extension::<PluginParams>();
                if let Some(params) = params {
                    params.flush_active(&mut handle, &input_events_view, &mut output_events_view);
                }
            }
        }

        // Zero host-owned output buffers for this block.
        for port in output_audio_ports.iter_mut() {
            for channel in port.iter_mut() {
                channel[..n_frames].fill(0.0);
            }
        }

        // Fill input event buffer with events falling in this block.
        input_events.clear();
        let block_end = block_start + n_frames as u64;
        for event in events {
            if event.frame < block_start || event.frame >= block_end {
                continue;
            }
            let time = (event.frame - block_start) as u32;
            match event.kind {
                EventKind::ParamValue { id, value } => {
                    if let Some(id) = ClapId::from_raw(id) {
                        let clap_event = ParamValueEvent::new(time, id, Pckn::match_all(), value);
                        input_events.push(&clap_event);
                    }
                }
                EventKind::NoteOn { key, velocity } => {
                    let Some(cfg) = note_input else {
                        continue;
                    };
                    match cfg.dialect {
                        NegotiatedNoteDialect::Clap => {
                            let clap_event = NoteOnEvent::new(
                                time,
                                Pckn::new(cfg.port_index, 0u16, key as u16, 0u32),
                                f64::from(velocity.clamp(0.0, 1.0)),
                            );
                            input_events.push(&clap_event);
                        }
                        NegotiatedNoteDialect::Midi => {
                            let vel = ((velocity.clamp(0.0, 1.0) * 127.0).round() as u8).max(1);
                            let midi_event = MidiEvent::new(
                                time,
                                cfg.port_index,
                                [0x90, key & 0x7f, vel & 0x7f],
                            );
                            input_events.push(&midi_event);
                        }
                    }
                }
                EventKind::NoteOff { key, velocity } => {
                    let Some(cfg) = note_input else {
                        continue;
                    };
                    match cfg.dialect {
                        NegotiatedNoteDialect::Clap => {
                            let clap_event = NoteOffEvent::new(
                                time,
                                Pckn::new(cfg.port_index, 0u16, key as u16, 0u32),
                                f64::from(velocity.clamp(0.0, 1.0)),
                            );
                            input_events.push(&clap_event);
                        }
                        NegotiatedNoteDialect::Midi => {
                            let midi_event =
                                MidiEvent::new(time, cfg.port_index, [0x80, key & 0x7f, 0]);
                            input_events.push(&midi_event);
                        }
                    }
                }
            }
        }

        output_events.clear();
        let input_events_view = input_events.as_input();
        let mut output_events_view = output_events.as_output();

        let input_port_buffers = input_audio_ports.iter_mut().map(|port| AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                port.iter_mut()
                    .map(|channel| InputChannel::variable(&mut channel[..n_frames])),
            ),
        });
        let audio_inputs = clap_input_ports.with_input_buffers(input_port_buffers);

        let output_port_buffers = output_audio_ports.iter_mut().map(|port| AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(
                port.iter_mut().map(|channel| &mut channel[..n_frames]),
            ),
        });
        let mut audio_outputs = clap_output_ports.with_output_buffers(output_port_buffers);

        {
            let _process_call_guard = ProcessCallGuard::enter();
            audio_processor
                .as_started_mut()
                .map_err(|e| AudioError::ProcessingFailed(format!("{e}")))?
                .process(
                    &audio_inputs,
                    &mut audio_outputs,
                    &input_events_view,
                    &mut output_events_view,
                    Some(block_start),
                    None,
                )
                .map_err(|e| AudioError::ProcessingFailed(format!("{e:?}")))?;
        }

        // Mix the main output port into the master planar buffer.
        let Some(main_port) = output_audio_ports.get(*main_output_index) else {
            return Ok(());
        };
        mixer.mix_into(main_port.as_slice(), audio, n_frames);

        Ok(())
    }

    fn profile(&self) -> HostProfile {
        self.profile
    }

    fn port_layout(&self) -> PortLayout {
        self.layout.clone()
    }

    fn set_mixer(&mut self, mixer: TrackMixer) {
        self.mixer = mixer;
    }

    fn mixer(&self) -> TrackMixer {
        self.mixer
    }
}
