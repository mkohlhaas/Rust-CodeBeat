use clack_extensions::audio_ports::{AudioPortRescanFlags, HostAudioPortsImpl};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePortsImpl, NoteDialects, NotePortRescanFlags,
};
use clack_host::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared host-side state for one plugin instance.
pub(crate) struct CodebeatHostShared {
    plugin_name: String,
    restart_requested: AtomicBool,
    process_requested: AtomicBool,
    callback_requested: AtomicBool,
}

impl CodebeatHostShared {
    pub(crate) fn new(plugin_name: String) -> Self {
        Self {
            plugin_name,
            restart_requested: AtomicBool::new(false),
            process_requested: AtomicBool::new(false),
            callback_requested: AtomicBool::new(false),
        }
    }

    pub(crate) fn log_info(&self, message: &str) {
        HostLogImpl::log(self, LogSeverity::Info, message);
    }
}

impl SharedHandler<'_> for CodebeatHostShared {
    fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::SeqCst);
    }

    fn request_process(&self) {
        self.process_requested.store(true, Ordering::SeqCst);
    }

    fn request_callback(&self) {
        self.callback_requested.store(true, Ordering::SeqCst);
    }
}

impl HostLogImpl for CodebeatHostShared {
    fn log(&self, severity: LogSeverity, message: &str) {
        eprintln!("[{severity}] {}: {message}", self.plugin_name);
    }
}

/// Main-thread host handler.
pub(crate) struct CodebeatHostMainThread<'a> {
    shared: &'a CodebeatHostShared,
}

impl<'a> CodebeatHostMainThread<'a> {
    pub(crate) fn new(shared: &'a CodebeatHostShared) -> Self {
        Self { shared }
    }
}

impl<'a> MainThreadHandler<'a> for CodebeatHostMainThread<'a> {}

impl HostAudioPortsImpl for CodebeatHostMainThread<'_> {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        true
    }

    fn rescan(&self, flags: AudioPortRescanFlags) {
        self.shared.log_info(&format!(
            "plugin requested audio-port rescan ({flags:?})"
        ));
    }
}

impl HostNotePortsImpl for CodebeatHostMainThread<'_> {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, flags: NotePortRescanFlags) {
        self.shared.log_info(&format!(
            "plugin requested note-port rescan ({flags:?})"
        ));
    }
}

/// Host handler bundle passed to Clack.
pub(crate) struct CodebeatHost;

impl HostHandlers for CodebeatHost {
    type Shared<'a> = CodebeatHostShared;
    type MainThread<'a> = CodebeatHostMainThread<'a>;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<clack_extensions::audio_ports::HostAudioPorts>()
            .register::<clack_extensions::note_ports::HostNotePorts>();
    }
}
