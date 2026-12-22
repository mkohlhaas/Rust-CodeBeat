use crate::main_loop::{ReactorEvents, ReactorState, ThreadPool, WakePipe, wait_for_events};
use clack_extensions::audio_ports::{AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl};
use clack_extensions::latency::{HostLatency, HostLatencyImpl};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialects, NotePortRescanFlags,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags,
};
#[cfg(unix)]
use clack_extensions::posix_fd::{FdFlags, HostPosixFd, HostPosixFdImpl};
use clack_extensions::state::{HostState, HostStateImpl};
use clack_extensions::thread_check::{HostThreadCheck, HostThreadCheckImpl};
use clack_extensions::thread_pool::{HostThreadPool, HostThreadPoolImpl, PluginThreadPool};
use clack_extensions::timer::{HostTimer, HostTimerImpl, TimerId};
use clack_host::prelude::*;
use std::cell::{Cell, OnceCell};
#[cfg(unix)]
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

thread_local! {
    static AUDIO_THREAD_DEPTH: Cell<u32> = const { Cell::new(0) };
    static PROCESS_CALL_DEPTH: Cell<u32> = const { Cell::new(0) };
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

/// Marks the current thread as being inside a plugin `process` callback while
/// alive, which is when CLAP allows `clap.thread-pool` requests.
pub(crate) struct ProcessCallGuard;

impl ProcessCallGuard {
    pub(crate) fn enter() -> Self {
        PROCESS_CALL_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for ProcessCallGuard {
    fn drop(&mut self) {
        PROCESS_CALL_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

fn is_in_process_call() -> bool {
    PROCESS_CALL_DEPTH.with(|depth| depth.get() > 0)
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
    reactor: Mutex<ReactorState>,
    wake: Option<WakePipe>,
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
                reactor: Mutex::new(ReactorState::new()),
                wake: WakePipe::new().ok(),
            }),
        }
    }

    pub(crate) fn log_info(&self, message: &str) {
        HostLogImpl::log(self, LogSeverity::Info, message);
    }

    fn wake(&self) {
        if let Some(wake) = &self.inner.wake {
            wake.wake();
        }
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

    pub(crate) fn take_restart_requested(&self) -> bool {
        self.inner.restart_requested.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_process_requested(&self) -> bool {
        self.inner.process_requested.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_callback_requested(&self) -> bool {
        self.inner.callback_requested.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn has_pending_main_thread_flags(&self) -> bool {
        self.inner.restart_requested.load(Ordering::Acquire)
            || self.inner.process_requested.load(Ordering::Acquire)
            || self.inner.callback_requested.load(Ordering::Acquire)
    }

    pub(crate) fn register_timer(&self, period_ms: u32) -> Result<u32, HostError> {
        let mut reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.register_timer(period_ms)
    }

    pub(crate) fn unregister_timer(&self, timer_id: u32) -> Result<(), HostError> {
        let mut reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.unregister_timer(timer_id)
    }

    pub(crate) fn is_timer_registered(&self, timer_id: u32) -> bool {
        let reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.is_timer_registered(timer_id)
    }

    #[cfg(unix)]
    pub(crate) fn register_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        let mut reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.register_fd(fd, flags.bits())
    }

    #[cfg(unix)]
    pub(crate) fn modify_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        let mut reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.modify_fd(fd, flags.bits())
    }

    #[cfg(unix)]
    pub(crate) fn unregister_fd(&self, fd: RawFd) -> Result<(), HostError> {
        let mut reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.unregister_fd(fd)
    }

    #[cfg(unix)]
    pub(crate) fn is_fd_registered(&self, fd: RawFd) -> bool {
        let reactor = self.inner.reactor.lock().unwrap_or_else(|e| e.into_inner());
        reactor.is_fd_registered(fd)
    }

    pub(crate) fn wait_for_events(&self, timeout: Duration) -> ReactorEvents {
        wait_for_events(&self.inner.reactor, self.inner.wake.as_ref(), timeout)
    }
}

impl SharedHandler<'_> for CodebeatHostShared {
    fn request_restart(&self) {
        self.inner.restart_requested.store(true, Ordering::Release);
        self.wake();
    }

    fn request_process(&self) {
        self.inner.process_requested.store(true, Ordering::Release);
        self.wake();
    }

    fn request_callback(&self) {
        self.inner.callback_requested.store(true, Ordering::Release);
        self.wake();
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
    plugin_handle: OnceCell<InitializedPluginHandle<'a>>,
}

impl<'a> CodebeatHostMainThread<'a> {
    pub(crate) fn new(shared: &'a CodebeatHostShared) -> Self {
        Self {
            shared,
            plugin_handle: OnceCell::new(),
        }
    }

    fn plugin_handle(&self) -> Option<InitializedPluginHandle<'a>> {
        self.plugin_handle.get().cloned()
    }
}

impl<'a> MainThreadHandler<'a> for CodebeatHostMainThread<'a> {
    fn initialized(&self, instance: InitializedPluginHandle<'a>) {
        let _ = self.plugin_handle.set(instance);
    }
}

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

impl HostTimerImpl for CodebeatHostMainThread<'_> {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        if !self.shared.is_main_thread() {
            return Err(HostError::Message(
                "clap.timer-support.register_timer called off the main thread",
            ));
        }
        let id = self.shared.register_timer(period_ms)?;
        self.shared
            .log_info(&format!("registered timer {id} with period {period_ms} ms"));
        Ok(TimerId(id))
    }

    fn unregister_timer(&self, timer_id: TimerId) -> Result<(), HostError> {
        if !self.shared.is_main_thread() {
            return Err(HostError::Message(
                "clap.timer-support.unregister_timer called off the main thread",
            ));
        }
        self.shared.unregister_timer(timer_id.0)?;
        self.shared
            .log_info(&format!("unregistered timer {}", timer_id.0));
        Ok(())
    }
}

#[cfg(unix)]
impl HostPosixFdImpl for CodebeatHostMainThread<'_> {
    fn register_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        if !self.shared.is_main_thread() {
            return Err(HostError::Message(
                "clap.posix-fd-support.register_fd called off the main thread",
            ));
        }
        self.shared.register_fd(fd, flags)?;
        self.shared
            .log_info(&format!("registered fd {fd} with flags {flags:?}"));
        Ok(())
    }

    fn modify_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        if !self.shared.is_main_thread() {
            return Err(HostError::Message(
                "clap.posix-fd-support.modify_fd called off the main thread",
            ));
        }
        self.shared.modify_fd(fd, flags)?;
        self.shared
            .log_info(&format!("modified fd {fd} with flags {flags:?}"));
        Ok(())
    }

    fn unregister_fd(&self, fd: RawFd) -> Result<(), HostError> {
        if !self.shared.is_main_thread() {
            return Err(HostError::Message(
                "clap.posix-fd-support.unregister_fd called off the main thread",
            ));
        }
        self.shared.unregister_fd(fd)?;
        self.shared.log_info(&format!("unregistered fd {fd}"));
        Ok(())
    }
}

/// Audio-thread host handler for one plugin instance.
pub(crate) struct CodebeatHostAudioProcessor<'a> {
    plugin_handle: InitializedPluginHandle<'a>,
    thread_pool_extension: Option<PluginThreadPool>,
}

impl<'a> CodebeatHostAudioProcessor<'a> {
    pub(crate) fn new(main_thread: &CodebeatHostMainThread<'a>) -> Self {
        let plugin_handle = main_thread
            .plugin_handle()
            .expect("plugin must be initialized before activation");
        let thread_pool_extension = plugin_handle.get_extension::<PluginThreadPool>();
        Self {
            plugin_handle,
            thread_pool_extension,
        }
    }
}

impl<'a> AudioProcessorHandler<'a> for CodebeatHostAudioProcessor<'a> {}

impl HostThreadPoolImpl for CodebeatHostAudioProcessor<'_> {
    fn request_exec(&mut self, task_count: u32) -> Result<(), HostError> {
        if !is_audio_thread_current() {
            return Err(HostError::Message(
                "clap.thread-pool.request_exec called off the audio thread",
            ));
        }
        if !is_in_process_call() {
            return Err(HostError::Message(
                "clap.thread-pool.request_exec called outside process",
            ));
        }
        if task_count == 0 {
            return Ok(());
        }
        let Some(thread_pool_extension) = self.thread_pool_extension else {
            return Err(HostError::Message(
                "plugin does not implement the plugin side of clap.thread-pool",
            ));
        };
        let Some(pool) = ThreadPool::global() else {
            return Err(HostError::Message("host thread pool unavailable"));
        };
        let plugin_handle = self.plugin_handle.clone();
        let completed = pool.execute_batch(task_count, move |task_index| {
            plugin_handle.access(|shared| {
                thread_pool_extension.exec(&shared, task_index);
            });
        });
        if completed {
            Ok(())
        } else {
            Err(HostError::Message("host thread pool is shut down"))
        }
    }
}

/// Host handler bundle passed to Clack.
pub(crate) struct CodebeatHost;

impl HostHandlers for CodebeatHost {
    type Shared<'a> = CodebeatHostShared;
    type MainThread<'a> = CodebeatHostMainThread<'a>;
    type AudioProcessor<'a> = CodebeatHostAudioProcessor<'a>;

    fn declare_extensions(builder: &mut HostExtensions<Self>, shared: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostThreadCheck>()
            .register::<HostTimer>()
            .register::<HostThreadPool>();
        #[cfg(unix)]
        builder.register::<HostPosixFd>();

        let requested = builder.requested_identifier().to_string_lossy();
        if builder.is_registered() {
            shared.log_info(&format!("host extension requested: {requested}"));
        } else {
            shared.log_info(&format!(
                "unsupported host extension requested: {requested} (returning NULL)"
            ));
        }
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

    #[test]
    fn timers_round_trip_through_shared_state() {
        let shared = CodebeatHostShared::new("test".to_string());
        let id = shared.register_timer(2).unwrap();
        assert!(shared.is_timer_registered(id));
        let events = shared.wait_for_events(Duration::from_millis(20));
        assert_eq!(events.timers, vec![id]);
        shared.unregister_timer(id).unwrap();
        assert!(!shared.is_timer_registered(id));
    }

    #[test]
    fn process_call_guard_tracks_thread_local_state() {
        assert!(!is_in_process_call());
        {
            let _guard = ProcessCallGuard::enter();
            assert!(is_in_process_call());
        }
        assert!(!is_in_process_call());
        let handle = std::thread::spawn(|| {
            assert!(!is_in_process_call());
            let _guard = ProcessCallGuard::enter();
            assert!(is_in_process_call());
        });
        handle.join().unwrap();
    }
}
