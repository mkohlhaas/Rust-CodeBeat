use crate::bundle::{load_bundle_entries, select_plugin};
use crate::error::ClapHostError;
use crate::host::{
    CodebeatHost, CodebeatHostAudioProcessor, CodebeatHostMainThread, CodebeatHostShared,
};
use crate::mixer::TrackMixer;
use crate::processor::{ClapPluginProcessor, NoteInputConfig};
use crate::types::{
    AudioConfig, AudioPortLayout, HostParamInfo, HostProfile, NegotiatedNoteDialect,
    NotePortLayout, PortLayout,
};
use clack_extensions::audio_ports::{AudioPortFlags, AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::latency::PluginLatency;
use clack_extensions::note_ports::{
    NoteDialect, NotePortInfo, NotePortInfoBuffer, PluginNotePorts,
};
use clack_extensions::params::{ParamInfoBuffer, PluginParams};
#[cfg(unix)]
use clack_extensions::posix_fd::{FdFlags, PluginPosixFd};
use clack_extensions::state::PluginState;
use clack_extensions::timer::{PluginTimer, TimerId};
use clack_host::prelude::*;
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

/// Summary of one main-thread event-loop service pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MainThreadService {
    /// Number of plugin `on_main_thread` callbacks invoked.
    pub callbacks: u32,
    /// Number of plugin timer ticks dispatched.
    pub timers: u32,
    /// Number of POSIX fd events dispatched.
    pub fd_events: u32,
    /// Number of plugin `request_restart` requests observed.
    pub restart_requests: u32,
    /// Number of plugin `request_process` requests observed.
    pub process_requests: u32,
}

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
    mixer: TrackMixer,
    shared: CodebeatHostShared,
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
        let shared_for_instance = shared.clone();
        let mut instance = PluginInstance::<CodebeatHost>::new(
            move |_| shared_for_instance,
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
            mixer: TrackMixer::default(),
            shared,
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

    /// Sets the track mixer applied when processors from this session are created.
    pub fn set_mixer(&mut self, mixer: TrackMixer) {
        self.mixer = mixer;
    }

    /// Returns the current track mixer configuration.
    pub fn mixer(&self) -> TrackMixer {
        self.mixer
    }

    /// Dumps the plugin's parameter table using plain CLAP values (not normalised).
    ///
    /// Returns an empty list if the plugin does not implement `clap.params`.
    pub fn param_list(&mut self) -> Result<Vec<HostParamInfo>, ClapHostError> {
        let handle = self.instance.plugin_handle();
        let Some(params) = handle.get_extension::<PluginParams>() else {
            return Ok(Vec::new());
        };
        let count = params.count(&handle);
        let mut info_buffer = ParamInfoBuffer::new();
        let mut result = Vec::with_capacity(count as usize);
        for index in 0..count {
            let Some(info) = params.get_info(&handle, index, &mut info_buffer) else {
                continue;
            };
            result.push(HostParamInfo {
                id: info.id.get(),
                name: lossy_string(info.name),
                module: lossy_string(info.module),
                min_value: info.min_value,
                max_value: info.max_value,
                default_value: info.default_value,
                flags: info.flags.bits(),
            });
        }
        Ok(result)
    }

    /// Reads one parameter's current plain value.
    pub fn param_value(&mut self, param_id: u32) -> Result<Option<f64>, ClapHostError> {
        let Some(id) = ClapId::from_raw(param_id) else {
            return Ok(None);
        };
        let handle = self.instance.plugin_handle();
        let Some(params) = handle.get_extension::<PluginParams>() else {
            return Ok(None);
        };
        Ok(params.get_value(&handle, id))
    }

    /// Saves the plugin's opaque state bytes using `clap.state`.
    pub fn save_state(&mut self) -> Result<Vec<u8>, ClapHostError> {
        let plugin_name = self.plugin_name.clone();
        let handle = self.instance.plugin_handle();
        let state = handle.get_extension::<PluginState>().ok_or_else(|| {
            ClapHostError::UnsupportedExtension(format!(
                "plugin {plugin_name:?} does not implement clap.state"
            ))
        })?;
        let mut bytes = Vec::new();
        state
            .save(&handle, &mut bytes)
            .map_err(|err| ClapHostError::State(format!("{plugin_name}: {err}")))?;
        Ok(bytes)
    }

    /// Loads opaque state bytes into the plugin using `clap.state`.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), ClapHostError> {
        let plugin_name = self.plugin_name.clone();
        {
            let handle = self.instance.plugin_handle();
            let state = handle.get_extension::<PluginState>().ok_or_else(|| {
                ClapHostError::UnsupportedExtension(format!(
                    "plugin {plugin_name:?} does not implement clap.state"
                ))
            })?;
            let mut cursor = Cursor::new(bytes);
            state
                .load(&handle, &mut cursor)
                .map_err(|err| ClapHostError::State(format!("{plugin_name}: {err}")))?;
        }
        if self.shared.take_params_flush_requested() {
            self.flush_params()?;
        }
        Ok(())
    }

    /// Flushes pending parameter changes while the plugin is inactive.
    ///
    /// When a plugin requests a flush while it is active, the audio processor
    /// services it with `params.flush_active` at the next block. This method
    /// covers the main-thread/inactive case, for example after `state.load`.
    pub fn flush_params(&mut self) -> Result<(), ClapHostError> {
        let plugin_name = self.plugin_name.clone();
        let Some(mut handle) = self.instance.inactive_plugin_handle() else {
            return Err(ClapHostError::State(format!(
                "{plugin_name}: cannot flush parameters while the plugin is active"
            )));
        };
        let Some(params) = handle.get_extension::<PluginParams>() else {
            return Ok(());
        };
        let input_events = EventBuffer::with_capacity(64);
        let mut output_events = EventBuffer::with_capacity(64);
        let input_view = input_events.as_input();
        let mut output_view = output_events.as_output();
        params.flush(&mut handle, &input_view, &mut output_view);
        Ok(())
    }

    /// Queries the plugin's reported latency in samples.
    pub fn latency_frames(&mut self) -> u32 {
        let handle = self.instance.plugin_handle();
        handle
            .get_extension::<PluginLatency>()
            .map_or(0, |latency| latency.get(&handle))
    }

    /// Returns and clears the plugin's `state.mark_dirty` notification.
    pub fn take_state_dirty(&self) -> bool {
        self.shared.take_state_dirty()
    }

    /// Returns and clears the plugin's `params.rescan` request.
    pub fn take_params_rescan_requested(&self) -> bool {
        self.shared.take_params_rescan_requested()
    }

    /// Returns and clears the plugin's `latency.changed` notification.
    pub fn take_latency_changed(&self) -> bool {
        self.shared.take_latency_changed()
    }

    /// Returns and clears the plugin's `request_restart` notification.
    pub fn take_restart_requested(&self) -> bool {
        self.shared.take_restart_requested()
    }

    /// Returns and clears the plugin's `request_process` notification.
    pub fn take_process_requested(&self) -> bool {
        self.shared.take_process_requested()
    }

    /// Returns and clears the plugin's `request_callback` notification.
    pub fn take_callback_requested(&self) -> bool {
        self.shared.take_callback_requested()
    }

    /// Services the main-thread event loop for up to `timeout`.
    ///
    /// This handles pending `on_main_thread` callbacks, `request_restart` /
    /// `request_process` notifications, due timers (`clap.timer-support`), and
    /// ready file descriptors (`clap.posix-fd-support`). Must be called on the
    /// same thread that created the session.
    pub fn poll_main_thread(&mut self, timeout: Duration) -> MainThreadService {
        let mut summary = MainThreadService::default();
        let mut wait_timeout = timeout;

        for _ in 0..8 {
            if self.handle_pending_main_thread_flags(&mut summary) {
                wait_timeout = Duration::ZERO;
            }

            let events = self.shared.wait_for_events(wait_timeout);
            wait_timeout = Duration::ZERO;

            if !events.timers.is_empty() {
                self.dispatch_timers(&events.timers, &mut summary);
            }
            #[cfg(unix)]
            if !events.fd_events.is_empty() {
                self.dispatch_fd_events(&events.fd_events, &mut summary);
            }

            if events.woken || self.shared.has_pending_main_thread_flags() {
                continue;
            }
            break;
        }

        summary
    }

    /// Non-blocking alias for [`Self::poll_main_thread`].
    pub fn service_main_thread(&mut self) -> MainThreadService {
        self.poll_main_thread(Duration::ZERO)
    }

    fn handle_pending_main_thread_flags(&mut self, summary: &mut MainThreadService) -> bool {
        let mut handled = false;
        if self.shared.take_callback_requested() {
            self.instance.call_on_main_thread_callback();
            summary.callbacks += 1;
            handled = true;
        }
        if self.shared.take_restart_requested() {
            self.shared.log_info("plugin requested restart");
            summary.restart_requests += 1;
            handled = true;
        }
        if self.shared.take_process_requested() {
            self.shared.log_info("plugin requested process");
            summary.process_requests += 1;
            handled = true;
        }
        handled
    }

    fn dispatch_timers(&mut self, timer_ids: &[u32], summary: &mut MainThreadService) {
        let handle = self.instance.plugin_handle();
        let Some(timer) = handle.get_extension::<PluginTimer>() else {
            return;
        };
        for &timer_id in timer_ids {
            if !self.shared.is_timer_registered(timer_id) {
                continue;
            }
            timer.on_timer(&handle, TimerId(timer_id));
            summary.timers += 1;
        }
    }

    #[cfg(unix)]
    fn dispatch_fd_events(&mut self, events: &[(i32, u32)], summary: &mut MainThreadService) {
        let handle = self.instance.plugin_handle();
        let Some(posix_fd) = handle.get_extension::<PluginPosixFd>() else {
            return;
        };
        for &(fd, bits) in events {
            if !self.shared.is_fd_registered(fd) {
                continue;
            }
            let flags = FdFlags::from_bits_truncate(bits);
            posix_fd.on_fd(&handle, fd, flags);
            summary.fd_events += 1;
        }
    }

    /// Activates the plugin, returning the audio-thread handle.
    ///
    /// `start_processing` is deferred to the first [`PluginProcessor::process_block`]
    /// call so it happens on the audio thread as required by CLAP.
    pub fn start(&mut self) -> Result<ClapPluginProcessor, ClapHostError> {
        let config = self.config;
        let stopped = self
            .instance
            .activate(
                |_shared, main_thread| CodebeatHostAudioProcessor::new(main_thread),
                config,
            )
            .map_err(|e| ClapHostError::Activation(format!("{e}")))?;

        Ok(ClapPluginProcessor::new(
            stopped,
            self.layout.clone(),
            self.main_output_index,
            self.note_input,
            config.max_frames_count as usize,
            self.profile,
            self.mixer,
            self.shared.clone(),
        ))
    }

    /// Stops processing (if still running) and deactivates the plugin.
    pub fn stop(&mut self, processor: ClapPluginProcessor) {
        let stopped = processor.stop();
        self.instance.deactivate(stopped);
    }

    /// Cleanly shuts down processing and deactivates the plugin.
    pub fn shutdown(&mut self, processor: ClapPluginProcessor) {
        self.stop(processor);
    }
}

fn lossy_string(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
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
        && let Some(dialect) = supported_runtime(preferred)
    {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::TrackMixer;
    use crate::processor::PluginProcessor;
    use crate::{AudioBuffers, HostClock, ScheduledEvent};
    use std::collections::HashSet;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;

    // JUCE-based plugins share process-global state (notably their message
    // manager), so tests that load real plugin bundles must not run on several
    // "main threads" at once.
    static PLUGIN_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_plugin_tests() -> MutexGuard<'static, ()> {
        PLUGIN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn test_config() -> AudioConfig {
        AudioConfig {
            sample_rate: 48_000.0,
            min_frames_count: 32,
            max_frames_count: 4096,
        }
    }

    fn maybe_load(path: &str) -> Option<ClapPluginSession> {
        let path = Path::new(path);
        if !path.exists() {
            eprintln!("skipping {}: bundle not installed", path.display());
            return None;
        }
        Some(ClapPluginSession::load(path, None, test_config()).expect("load plugin"))
    }

    #[test]
    fn surge_xt_params_state_and_latency() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Surge XT.clap") else {
            return;
        };
        let params = session.param_list().expect("param_list");
        assert!(!params.is_empty(), "Surge XT should expose parameters");
        let unique_ids: HashSet<u32> = params.iter().map(|param| param.id).collect();
        assert_eq!(unique_ids.len(), params.len());
        for param in &params {
            assert!(param.min_value.is_finite());
            assert!(param.max_value.is_finite());
            assert!(param.min_value <= param.max_value);
            assert!(!param.name.is_empty());
        }
        let first = &params[0];
        let value = session
            .param_value(first.id)
            .expect("param_value")
            .expect("known parameter id");
        assert!(value.is_finite());

        let state = session.save_state().expect("save_state");
        assert!(!state.is_empty());
        session.load_state(&state).expect("load_state");
        session.flush_params().expect("flush_params");
        let _ = session.latency_frames();
    }

    #[test]
    fn dexed_params_and_state() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Dexed.clap") else {
            return;
        };
        let params = session.param_list().expect("param_list");
        assert!(!params.is_empty(), "Dexed should expose parameters");
        let state = session.save_state().expect("save_state");
        assert!(!state.is_empty());
        session.load_state(&state).expect("load_state");
    }

    #[test]
    fn cardinal_params_are_plain_and_state_roundtrips() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Cardinal.clap") else {
            return;
        };
        let params = session.param_list().expect("param_list");
        assert!(!params.is_empty(), "Cardinal should expose parameters");
        assert!(
            params
                .iter()
                .any(|param| param.max_value > 1.0 || param.min_value < 0.0),
            "expected plain CLAP parameter ranges in Cardinal"
        );
        let state = session.save_state().expect("save_state");
        assert!(!state.is_empty());
        session.load_state(&state).expect("load_state");
        session.flush_params().expect("flush_params");
        let _ = session.latency_frames();
    }

    #[test]
    fn cardinal_param_event_updates_plain_value() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Cardinal.clap") else {
            return;
        };
        let params = session.param_list().expect("param_list");
        let param = params
            .iter()
            .find(|param| {
                param.max_value > param.min_value
                    && !param.is_readonly()
                    && !param.is_stepped()
                    && !param.is_hidden()
            })
            .expect("an automatable continuous parameter");
        let target = (param.min_value + param.max_value) / 2.0;
        let mut processor = session.start().expect("start");
        let events = [ScheduledEvent::param_value(0, param.id, target)];
        let mut audio = AudioBuffers::new(2, 64);
        processor
            .process_block(0, 64, &events, &mut audio)
            .expect("process block");
        let value = session.param_value(param.id).expect("param_value");
        session.stop(processor);
        assert!(
            (value.expect("parameter value") - target).abs() < 1e-6,
            "expected {target}, got {value:?}"
        );
    }

    #[test]
    fn track_mixer_is_applied_during_processing() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Surge XT.clap") else {
            return;
        };
        session.set_mixer(TrackMixer {
            gain: 1.0,
            pan: 0.0,
            mute: true,
        });
        let mut processor = session.start().expect("start");
        assert!(processor.mixer().mute);
        let events = [
            ScheduledEvent::note_on(0, 60, 0.8),
            ScheduledEvent::note_off(4000, 60, 0.0),
        ];
        let mut audio = AudioBuffers::new(2, 1024);
        for block in 0..4 {
            audio.clear(1024);
            processor
                .process_block(block * 1024, 1024, &events, &mut audio)
                .expect("process block");
            assert!(
                audio.channel(0)[..1024].iter().all(|&sample| sample == 0.0),
                "muted track should produce silence"
            );
        }
        processor.set_mixer(TrackMixer::default());
        audio.clear(1024);
        processor
            .process_block(4096, 1024, &events, &mut audio)
            .expect("process block");
        assert!(
            audio.channel(0)[..1024].iter().any(|&sample| sample != 0.0),
            "unmuted Surge XT should produce audio"
        );
        session.stop(processor);
    }

    #[test]
    fn shutdown_stops_processing_cleanly() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Dexed.clap") else {
            return;
        };
        let processor = session.start().expect("start");
        session.shutdown(processor);
        let clock = HostClock::new(48_000.0);
        clock.advance(128);
        assert_eq!(clock.clock_info().frame, 128);
    }

    #[test]
    fn main_loop_dispatches_plugin_timer() {
        let _plugin_guard = lock_plugin_tests();
        let Some(mut session) = maybe_load("/usr/lib/clap/Dexed.clap") else {
            return;
        };
        let started = Instant::now();
        let mut ticks = 0;
        while ticks == 0 && started.elapsed() < Duration::from_millis(500) {
            ticks += session.poll_main_thread(Duration::from_millis(25)).timers;
        }
        assert!(ticks > 0, "expected at least one Dexed timer tick");
    }

    #[test]
    fn installed_juce_and_dpf_plugins_load_and_process() {
        let _plugin_guard = lock_plugin_tests();
        let cases: &[(&str, Option<&str>)] = &[
            ("/usr/lib/clap/Dexed.clap", None),
            ("/usr/lib/clap/Stochas.clap", None),
            ("/usr/lib/clap/Surge XT.clap", None),
            ("/usr/lib/clap/Surge XT Effects.clap", None),
            (
                "/usr/lib/clap/Cardinal.clap",
                Some("studio.kx.distrho.cardinal"),
            ),
            (
                "/usr/lib/clap/Cardinal.clap",
                Some("studio.kx.distrho.cardinal#synth"),
            ),
            (
                "/usr/lib/clap/Cardinal.clap",
                Some("studio.kx.distrho.cardinal#fx"),
            ),
        ];

        let mut covered = 0;
        for &(bundle, plugin_id) in cases {
            if !Path::new(bundle).exists() {
                eprintln!("skipping {}: bundle not installed", bundle);
                continue;
            }
            let mut session = ClapPluginSession::load(bundle, plugin_id, test_config())
                .unwrap_or_else(|err| panic!("load {bundle} ({plugin_id:?}): {err}"));
            assert!(!session.layout().audio_outputs.is_empty());
            let mut processor = session
                .start()
                .unwrap_or_else(|err| panic!("start {bundle} ({plugin_id:?}): {err}"));
            let events = if session.layout().note_inputs.is_empty() {
                Vec::new()
            } else {
                vec![
                    ScheduledEvent::note_on(0, 60, 0.8),
                    ScheduledEvent::note_off(511, 60, 0.0),
                ]
            };
            let mut audio = AudioBuffers::new(2, 1024);
            for block in 0..2 {
                audio.clear(1024);
                processor
                    .process_block(block * 1024, 1024, &events, &mut audio)
                    .unwrap_or_else(|err| {
                        panic!("process {bundle} ({plugin_id:?}) block {block}: {err}")
                    });
                let _ = session.poll_main_thread(Duration::from_millis(5));
            }
            session.stop(processor);
            covered += 1;
        }
        if covered == 0 {
            eprintln!("skipping plugin coverage: no known bundles installed");
        }
    }
}
