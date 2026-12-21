use clack_common::events::event_types::{MidiEvent, NoteOffEvent, NoteOnEvent};
use clack_host::prelude::*;
use crate::events::{EventKind, ScheduledEvent};
use crate::host::CodebeatHost;
use crate::types::{
    AudioBuffers, AudioError, HostProfile, NegotiatedNoteDialect, PortLayout,
};

/// Negotiated note input port used for M1 note dispatch.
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
}

/// A started CLAP plugin plus all host-owned buffers it needs.
pub struct ClapPluginProcessor {
    started: StartedPluginAudioProcessor<CodebeatHost>,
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
}

impl ClapPluginProcessor {
    pub(crate) fn new(
        started: StartedPluginAudioProcessor<CodebeatHost>,
        layout: PortLayout,
        main_output_index: usize,
        note_input: Option<NoteInputConfig>,
        max_frames: usize,
        profile: HostProfile,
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
            started,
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
        }
    }

    pub(crate) fn stop(self) -> StoppedPluginAudioProcessor<CodebeatHost> {
        self.started.stop_processing()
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

        let Self {
            started,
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
        } = self;
        let note_input = *note_input;

        // Zero host-owned output buffers for this block.
        for port in output_audio_ports.iter_mut() {
            for channel in port.iter_mut() {
                channel[..n_frames].fill(0.0);
            }
        }

        // Fill input event buffer with events falling in this block.
        input_events.clear();
        let block_end = block_start + n_frames as u64;
        if let Some(cfg) = note_input {
            for event in events {
                if event.frame < block_start || event.frame >= block_end {
                    continue;
                }
                let time = (event.frame - block_start) as u32;
                match cfg.dialect {
                    NegotiatedNoteDialect::Clap => match event.kind {
                        EventKind::NoteOn { key, velocity } => {
                            let clap_event = NoteOnEvent::new(
                                time,
                                Pckn::new(cfg.port_index, 0u16, key as u16, 0u32),
                                f64::from(velocity.clamp(0.0, 1.0)),
                            );
                            input_events.push(&clap_event);
                        }
                        EventKind::NoteOff { key, velocity } => {
                            let clap_event = NoteOffEvent::new(
                                time,
                                Pckn::new(cfg.port_index, 0u16, key as u16, 0u32),
                                f64::from(velocity.clamp(0.0, 1.0)),
                            );
                            input_events.push(&clap_event);
                        }
                    },
                    NegotiatedNoteDialect::Midi => match event.kind {
                        EventKind::NoteOn { key, velocity } => {
                            let vel = ((velocity.clamp(0.0, 1.0) * 127.0).round() as u8).max(1);
                            let midi_event = MidiEvent::new(
                                time,
                                cfg.port_index,
                                [0x90, key & 0x7f, vel & 0x7f],
                            );
                            input_events.push(&midi_event);
                        }
                        EventKind::NoteOff { key, .. } => {
                            let midi_event =
                                MidiEvent::new(time, cfg.port_index, [0x80, key & 0x7f, 0]);
                            input_events.push(&midi_event);
                        }
                    },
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

        started
            .process(
                &audio_inputs,
                &mut audio_outputs,
                &input_events_view,
                &mut output_events_view,
                Some(block_start),
                None,
            )
            .map_err(|e| AudioError::ProcessingFailed(format!("{e:?}")))?;

        // Sum the main output port into the master planar buffer (stereo).
        let Some(main_port) = output_audio_ports.get(*main_output_index) else {
            return Ok(());
        };
        if main_port.is_empty() || audio.channel_count() == 0 {
            return Ok(());
        }

        if main_port.len() == 1 {
            let src = &main_port[0][..n_frames];
            let dst = audio.channel_mut(0);
            for (d, s) in dst[..n_frames].iter_mut().zip(src) {
                *d += *s;
            }
            if audio.channel_count() >= 2 {
                let dst = audio.channel_mut(1);
                for (d, s) in dst[..n_frames].iter_mut().zip(src) {
                    *d += *s;
                }
            }
        } else {
            let channels_to_mix = main_port.len().min(audio.channel_count()).min(2);
            for (channel_index, channel_samples) in main_port.iter().enumerate().take(channels_to_mix) {
                let src = &channel_samples[..n_frames];
                let dst = audio.channel_mut(channel_index);
                for (d, s) in dst[..n_frames].iter_mut().zip(src) {
                    *d += *s;
                }
            }
        }

        Ok(())
    }

    fn profile(&self) -> HostProfile {
        self.profile
    }

    fn port_layout(&self) -> PortLayout {
        self.layout.clone()
    }
}
