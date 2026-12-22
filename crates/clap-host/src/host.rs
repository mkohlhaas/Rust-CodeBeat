use clack_extensions::audio_ports::{AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl};
use clack_extensions::latency::{HostLatency, HostLatencyImpl};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialects, NotePortRescanFlags,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags,
};
use clack_extensions::state::{HostState, HostStateImpl};
use clack_extensions::thread_check::{HostThreadCheck, HostThreadCheckImpl};
use clack_host::prelude::*;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;

thread_local! {
    static AUDIO_THREAD_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Marks the current thread as an audio thread for `clap.thread-check` while alive.
pub(crate) struct AudioThreadGuard;

impl AudioThreadGuard {
    pub(crate) fn enter() -> Self {
        AUDIO_THREAD_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for AudioThreadGuard {
    fn drop(&mut self) {
        AUDIO_THREAD_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

fn is_audio_thread_current() -> bool {
    AUDIO_THREAD_DEPTH.with(|depth| depth.get() > 0)
}

struct CodebeatHostSharedInner {
    plugin_name: String,
    main_thread_id: ThreadId,
    restart_requested: AtomicBool,
    process_requested: AtomicBool,
    callback_requested: AtomicBool,
    params_flush_requested: AtomicBool,
    params_rescan_requested: AtomicBool,
    latency_changed: AtomicBool,
    state_dirty: AtomicBool,
}

/// Shared host-side state for one plugin instance.
#[derive(Clone)]
pub(crate) struct CodebeatHostShared {
    inner: Arc<CodebeatHostSharedInner>,
}

impl CodebeatHostShared {
    pub(crate) fn new(plugin_name: String) -> Self {
        Self {
            inner: Arc::new(CodebeatHostSharedInner {
                plugin_name,
                main_thread_id: std::thread::current().id(),
                restart_requested: AtomicBool::new(false),
                process_requested: AtomicBool::new(false),
                callback_requested: AtomicBool::new(false),
                params_flush_requested: AtomicBool::new(false),
                params_rescan_requested: AtomicBool::new(false),
                latency_changed: AtomicBool::new(false),
                state_dirty: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn log_info(&self, message: &str) {
        HostLogImpl::log(self, LogSeverity::Info, message);
    }

    pub(crate) fn take_params_flush_requested(&self) -> bool {
        self.inner
            .params_flush_requested
            .swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_params_rescan_requested(&self) -> bool {
        self.inner
            .params_rescan_requested
            .swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_latency_changed(&self) -> bool {
        self.inner.latency_changed.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_state_dirty(&self) -> bool {
        self.inner.state_dirty.swap(false, Ordering::AcqRel)
    }
}

impl SharedHandler<'_> for CodebeatHostShared {
    fn request_restart(&self) {
        self.inner.restart_requested.store(true, Ordering::Release);
    }

    fn request_process(&self) {
        self.inner.process_requested.store(true, Ordering::Release);
    }

    fn request_callback(&self) {
        self.inner.callback_requested.store(true, Ordering::Release);
    }
}

impl HostParamsImplShared for CodebeatHostShared {
    fn request_flush(&self) {
        self.inner
            .params_flush_requested
            .store(true, Ordering::Release);
    }
}

impl HostThreadCheckImpl for CodebeatHostShared {
    fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.inner.main_thread_id
    }

    fn is_audio_thread(&self) -> bool {
        is_audio_thread_current()
    }
}

impl HostLogImpl for CodebeatHostShared {
    fn log(&self, severity: LogSeverity, message: &str) {
        eprintln!("[{severity}] {}: {message}", self.inner.plugin_name);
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
        self.shared
            .log_info(&format!("plugin requested audio-port rescan ({flags:?})"));
    }
}

impl HostNotePortsImpl for CodebeatHostMainThread<'_> {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, flags: NotePortRescanFlags) {
        self.shared
            .log_info(&format!("plugin requested note-port rescan ({flags:?})"));
    }
}

impl HostParamsImplMainThread for CodebeatHostMainThread<'_> {
    fn rescan(&self, flags: ParamRescanFlags) {
        self.shared
            .inner
            .params_rescan_requested
            .store(true, Ordering::Release);
        self.shared
            .log_info(&format!("plugin requested parameter rescan ({flags:?})"));
    }

    fn clear(&self, param_id: ClapId, flags: ParamClearFlags) {
        self.shared.log_info(&format!(
            "plugin requested parameter clear for {} ({flags:?})",
            param_id.get()
        ));
    }
}

impl HostStateImpl for CodebeatHostMainThread<'_> {
    fn mark_dirty(&self) {
        self.shared.inner.state_dirty.store(true, Ordering::Release);
    }
}

impl HostLatencyImpl for CodebeatHostMainThread<'_> {
    fn changed(&self) {
        self.shared
            .inner
            .latency_changed
            .store(true, Ordering::Release);
        self.shared.log_info("plugin requested latency re-query");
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
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostThreadCheck>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_state_accumulates_and_clears_requests() {
        let shared = CodebeatHostShared::new("test".to_string());
        assert!(!shared.take_params_flush_requested());
        HostParamsImplShared::request_flush(&shared);
        assert!(shared.take_params_flush_requested());
        assert!(!shared.take_params_flush_requested());

        shared.request_restart();
        shared.request_process();
        shared.request_callback();
        assert!(shared.inner.restart_requested.load(Ordering::Acquire));
        assert!(shared.inner.process_requested.load(Ordering::Acquire));
        assert!(shared.inner.callback_requested.load(Ordering::Acquire));
    }

    #[test]
    fn main_thread_and_audio_thread_detection() {
        let shared = CodebeatHostShared::new("test".to_string());
        assert!(shared.is_main_thread());
        assert!(!shared.is_audio_thread());

        let guard = AudioThreadGuard::enter();
        assert!(shared.is_audio_thread());
        assert!(shared.is_main_thread());
        drop(guard);
        assert!(!shared.is_audio_thread());

        let other = shared.clone();
        let handle = std::thread::spawn(move || {
            assert!(!other.is_main_thread());
            assert!(!other.is_audio_thread());
        });
        handle.join().unwrap();
    }
}
