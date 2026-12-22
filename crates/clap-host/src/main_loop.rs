//! Main-thread event loop primitives: timer queue, POSIX fd poll set, and a
//! small shared thread pool used by `clap.thread-pool`.

use clack_host::prelude::HostError;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct TimerEntry {
    period: Duration,
    next_deadline: Instant,
}

/// Per-plugin main-thread reactor state (timers and registered descriptors).
pub(crate) struct ReactorState {
    timers: HashMap<u32, TimerEntry>,
    next_timer_id: u32,
    #[cfg(unix)]
    fds: BTreeMap<i32, u32>,
}

impl ReactorState {
    pub(crate) fn new() -> Self {
        Self {
            timers: HashMap::new(),
            next_timer_id: 0,
            #[cfg(unix)]
            fds: BTreeMap::new(),
        }
    }

    pub(crate) fn register_timer(&mut self, period_ms: u32) -> Result<u32, HostError> {
        let period = Duration::from_millis(u64::from(period_ms.max(1)));
        let id = self.next_timer_id;
        self.next_timer_id = self
            .next_timer_id
            .checked_add(1)
            .ok_or(HostError::Message("CLAP timer id space exhausted"))?;
        self.timers.insert(
            id,
            TimerEntry {
                period,
                next_deadline: Instant::now() + period,
            },
        );
        Ok(id)
    }

    pub(crate) fn unregister_timer(&mut self, timer_id: u32) -> Result<(), HostError> {
        self.timers
            .remove(&timer_id)
            .map(|_| ())
            .ok_or(HostError::Message("unknown CLAP timer id"))
    }

    pub(crate) fn is_timer_registered(&self, timer_id: u32) -> bool {
        self.timers.contains_key(&timer_id)
    }

    fn next_timer_deadline(&self) -> Option<Instant> {
        self.timers.values().map(|timer| timer.next_deadline).min()
    }

    fn collect_due_timers(&mut self, now: Instant) -> Vec<u32> {
        let mut due = Vec::new();
        for (&id, timer) in self.timers.iter_mut() {
            if timer.next_deadline <= now {
                due.push(id);
                timer.next_deadline = now + timer.period;
            }
        }
        due.sort_unstable();
        due
    }

    #[cfg(unix)]
    pub(crate) fn register_fd(&mut self, fd: i32, flags_bits: u32) -> Result<(), HostError> {
        if fd < 0 {
            return Err(HostError::Message("invalid POSIX file descriptor"));
        }
        if self.fds.contains_key(&fd) {
            return Err(HostError::Message(
                "POSIX file descriptor is already registered",
            ));
        }
        self.fds.insert(fd, flags_bits);
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn modify_fd(&mut self, fd: i32, flags_bits: u32) -> Result<(), HostError> {
        let Some(flags) = self.fds.get_mut(&fd) else {
            return Err(HostError::Message(
                "POSIX file descriptor is not registered",
            ));
        };
        *flags = flags_bits;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn unregister_fd(&mut self, fd: i32) -> Result<(), HostError> {
        self.fds.remove(&fd).map(|_| ()).ok_or(HostError::Message(
            "POSIX file descriptor is not registered",
        ))
    }

    #[cfg(unix)]
    pub(crate) fn is_fd_registered(&self, fd: i32) -> bool {
        self.fds.contains_key(&fd)
    }
}

/// Self-pipe used to wake a blocked `poll` when a plugin calls
/// `request_callback`, `request_restart`, or `request_process` from any thread.
#[cfg(unix)]
pub(crate) struct WakePipe {
    read_fd: i32,
    write_fd: i32,
}

#[cfg(unix)]
impl WakePipe {
    pub(crate) fn new() -> io::Result<Self> {
        let mut fds = [0i32; 2];
        // SAFETY: fds is a valid two-element array.
        let result = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn read_fd(&self) -> i32 {
        self.read_fd
    }

    pub(crate) fn wake(&self) {
        let byte = 1u8;
        // SAFETY: write_fd is a valid descriptor for the lifetime of self.
        unsafe {
            libc::write(self.write_fd, (&byte as *const u8).cast(), 1);
        }
    }

    fn drain(&self) -> bool {
        let mut buffer = [0u8; 64];
        let mut drained = false;
        loop {
            // SAFETY: read_fd is valid and buffer has space for 64 bytes.
            let read =
                unsafe { libc::read(self.read_fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                drained = true;
                continue;
            }
            if read == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        drained
    }
}

#[cfg(unix)]
impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: these descriptors are owned by this WakePipe and closed once.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct WakePipe;

#[cfg(not(unix))]
impl WakePipe {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub(crate) fn wake(&self) {}

    fn drain(&self) -> bool {
        false
    }
}

#[derive(Debug, Default)]
pub(crate) struct ReactorEvents {
    pub(crate) timers: Vec<u32>,
    pub(crate) fd_events: Vec<(i32, u32)>,
    pub(crate) woken: bool,
}

#[cfg(unix)]
fn duration_to_poll_ms(duration: Duration) -> libc::c_int {
    if duration.is_zero() {
        return 0;
    }
    // Round up so `poll` never returns before the requested deadline because of
    // millisecond truncation (which would make a due timer fire a whole poll
    // cycle late).
    let mut millis = duration.as_millis();
    if !duration.subsec_nanos().is_multiple_of(1_000_000) {
        millis = millis.saturating_add(1);
    }
    millis.max(1).min(libc::c_int::MAX as u128) as libc::c_int
}

/// Waits up to `timeout` for timers, registered POSIX fds, or wakeups, then
/// collects everything that is ready.
#[cfg(unix)]
pub(crate) fn wait_for_events(
    reactor: &Mutex<ReactorState>,
    wake: Option<&WakePipe>,
    timeout: Duration,
) -> ReactorEvents {
    use clack_extensions::posix_fd::FdFlags;

    let now = Instant::now();
    let timer_wait = {
        let state = reactor.lock().unwrap_or_else(|e| e.into_inner());
        state
            .next_timer_deadline()
            .map(|deadline| deadline.saturating_duration_since(now))
    };
    let wait = match timer_wait {
        Some(timer_wait) => timeout.min(timer_wait),
        None => timeout,
    };

    let mut pollfds: Vec<libc::pollfd> = Vec::new();
    let wake_index = wake.map(|wake| {
        pollfds.push(libc::pollfd {
            fd: wake.read_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        pollfds.len() - 1
    });

    let fd_entries: Vec<(i32, u32)> = {
        let state = reactor.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(unix)]
        {
            state.fds.iter().map(|(&fd, &bits)| (fd, bits)).collect()
        }
        #[cfg(not(unix))]
        {
            let _ = &state;
            Vec::new()
        }
    };
    let fd_start = pollfds.len();
    for &(fd, bits) in &fd_entries {
        let flags = FdFlags::from_bits_truncate(bits);
        let mut events = 0;
        if flags.contains(FdFlags::READ) {
            events |= libc::POLLIN;
        }
        if flags.contains(FdFlags::WRITE) {
            events |= libc::POLLOUT;
        }
        pollfds.push(libc::pollfd {
            fd,
            events,
            revents: 0,
        });
    }

    let mut events = ReactorEvents::default();
    let deadline = Instant::now() + wait;
    loop {
        for pollfd in &mut pollfds {
            pollfd.revents = 0;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = duration_to_poll_ms(remaining);
        // SAFETY: pollfds is a valid slice of pollfd structures.
        let result = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            )
        };

        if result < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted && !remaining.is_zero() {
                continue;
            }
            break;
        }

        if result > 0 {
            if let Some(index) = wake_index
                && pollfds[index].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0
                && let Some(wake) = wake
            {
                events.woken = wake.drain();
            }
            for (index, &(fd, bits)) in fd_entries.iter().enumerate() {
                let revents = pollfds[fd_start + index].revents;
                if revents == 0 {
                    continue;
                }
                let registered = FdFlags::from_bits_truncate(bits);
                let mut triggered = 0u32;
                if revents & libc::POLLIN != 0 && registered.contains(FdFlags::READ) {
                    triggered |= FdFlags::READ.bits();
                }
                if revents & libc::POLLOUT != 0 && registered.contains(FdFlags::WRITE) {
                    triggered |= FdFlags::WRITE.bits();
                }
                if revents & libc::POLLHUP != 0 && registered.contains(FdFlags::READ) {
                    triggered |= FdFlags::READ.bits();
                }
                if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    triggered |= FdFlags::ERROR.bits();
                }
                if triggered != 0 {
                    events.fd_events.push((fd, triggered));
                }
            }
        }
        break;
    }

    let now = Instant::now();
    {
        let mut state = reactor.lock().unwrap_or_else(|e| e.into_inner());
        events.timers = state.collect_due_timers(now);
    }
    events
}

#[cfg(not(unix))]
pub(crate) fn wait_for_events(
    reactor: &Mutex<ReactorState>,
    _wake: Option<&WakePipe>,
    timeout: Duration,
) -> ReactorEvents {
    if !timeout.is_zero() {
        thread::sleep(timeout);
    }
    let now = Instant::now();
    let mut events = ReactorEvents::default();
    let mut state = reactor.lock().unwrap_or_else(|e| e.into_inner());
    events.timers = state.collect_due_timers(now);
    events
}

type Job = Box<dyn FnOnce() + Send + 'static>;

struct PoolShared {
    queue: Mutex<VecDeque<Job>>,
    available: Condvar,
    shutdown: AtomicBool,
}

/// Small persistent worker pool backing `clap.thread-pool`.
pub(crate) struct ThreadPool {
    shared: Arc<PoolShared>,
    workers: Vec<JoinHandle<()>>,
}

impl ThreadPool {
    pub(crate) fn new(worker_count: usize) -> io::Result<Self> {
        let worker_count = worker_count.max(1);
        let shared = Arc::new(PoolShared {
            queue: Mutex::new(VecDeque::new()),
            available: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker_shared = Arc::clone(&shared);
            match thread::Builder::new()
                .name(format!("codebeat-pool-{index}"))
                .spawn(move || worker_loop(worker_shared))
            {
                Ok(handle) => workers.push(handle),
                Err(err) => {
                    shared.shutdown.store(true, Ordering::Release);
                    shared.available.notify_all();
                    for worker in workers {
                        let _ = worker.join();
                    }
                    return Err(err);
                }
            }
        }
        Ok(Self { shared, workers })
    }

    pub(crate) fn global() -> Option<&'static ThreadPool> {
        static POOL: OnceLock<Option<ThreadPool>> = OnceLock::new();
        POOL.get_or_init(|| {
            let cpus = thread::available_parallelism().map_or(2, |n| n.get());
            let workers = cpus.saturating_sub(1).clamp(1, 8);
            ThreadPool::new(workers).ok()
        })
        .as_ref()
    }

    /// Runs `task(index)` for every index in `0..task_count` on the pool and
    /// blocks until all tasks have completed.
    pub(crate) fn execute_batch<'a, F>(&self, task_count: u32, task: F) -> bool
    where
        F: Fn(u32) + Send + Sync + 'a,
    {
        if task_count == 0 {
            return true;
        }
        if self.shared.shutdown.load(Ordering::Acquire) {
            return false;
        }

        let task: Arc<dyn Fn(u32) + Send + Sync + 'a> = Arc::new(task);
        // SAFETY: execute_batch waits for every enqueued task to finish before
        // returning, so no job can observe captured data after lifetime `'a`
        // ends.
        let task: Arc<dyn Fn(u32) + Send + Sync + 'static> = unsafe { std::mem::transmute(task) };
        let completed = Arc::new((Mutex::new(task_count as usize), Condvar::new()));

        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            for index in 0..task_count {
                let task = Arc::clone(&task);
                let completed = Arc::clone(&completed);
                queue.push_back(Box::new(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        task(index);
                    }));
                    let (lock, condvar) = &*completed;
                    let mut remaining = lock.lock().unwrap_or_else(|e| e.into_inner());
                    *remaining = remaining.saturating_sub(1);
                    if *remaining == 0 {
                        condvar.notify_all();
                    }
                }));
            }
            self.shared.available.notify_all();
        }

        let (lock, condvar) = &*completed;
        let mut remaining = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *remaining > 0 {
            remaining = condvar.wait(remaining).unwrap_or_else(|e| e.into_inner());
        }
        true
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        {
            let _queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.available.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let job = {
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                if shared.shutdown.load(Ordering::Acquire) {
                    return;
                }
                queue = shared
                    .available
                    .wait(queue)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        job();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn timer_queue_registers_and_collects_due_timers() {
        let mut state = ReactorState::new();
        let id = state.register_timer(5).unwrap();
        assert!(state.is_timer_registered(id));
        assert!(state.next_timer_deadline().is_some());
        assert!(state.collect_due_timers(Instant::now()).is_empty());

        let due = state.collect_due_timers(Instant::now() + Duration::from_millis(10));
        assert_eq!(due, vec![id]);
        assert!(
            state
                .collect_due_timers(Instant::now() + Duration::from_millis(10))
                .is_empty()
        );

        state.unregister_timer(id).unwrap();
        assert!(!state.is_timer_registered(id));
        assert!(state.unregister_timer(id).is_err());
    }

    #[test]
    fn thread_pool_runs_all_tasks_and_waits() {
        let pool = ThreadPool::new(2).unwrap();
        let total = Arc::new(AtomicUsize::new(0));
        let total_for_task = Arc::clone(&total);
        let indices = Arc::new(Mutex::new(Vec::new()));
        let indices_for_task = Arc::clone(&indices);
        assert!(pool.execute_batch(32, move |index| {
            total_for_task.fetch_add(1, Ordering::Relaxed);
            indices_for_task.lock().unwrap().push(index);
        }));
        assert_eq!(total.load(Ordering::Acquire), 32);
        let mut seen = indices.lock().unwrap().clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..32).collect::<Vec<_>>());
    }

    #[cfg(unix)]
    #[test]
    fn fd_poll_set_reports_ready_descriptor() {
        use clack_extensions::posix_fd::FdFlags;
        use std::os::unix::io::FromRawFd;

        let mut fds = [0i32; 2];
        // SAFETY: fds is a valid two-element array.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let reactor = Mutex::new(ReactorState::new());
        reactor
            .lock()
            .unwrap()
            .register_fd(fds[0], FdFlags::READ.bits())
            .unwrap();
        reactor
            .lock()
            .unwrap()
            .modify_fd(fds[0], (FdFlags::READ | FdFlags::ERROR).bits())
            .unwrap();

        // SAFETY: fd is owned by the one-byte write below.
        let read_end = unsafe { std::fs::File::from_raw_fd(fds[0]) };
        // SAFETY: fd is owned by the one-byte write below.
        let mut write_end = unsafe { std::fs::File::from_raw_fd(fds[1]) };
        use std::io::Write;
        write_end.write_all(&[7u8]).unwrap();

        let events = wait_for_events(&reactor, None, Duration::from_millis(50));
        assert!(
            events
                .fd_events
                .iter()
                .any(|&(fd, bits)| fd == fds[0] && bits & FdFlags::READ.bits() != 0),
            "expected READ event, got {:?}",
            events.fd_events
        );

        reactor.lock().unwrap().unregister_fd(fds[0]).unwrap();
        assert!(!reactor.lock().unwrap().is_fd_registered(fds[0]));
        drop(read_end);
        drop(write_end);
    }

    #[cfg(unix)]
    #[test]
    fn poll_timeout_rounds_up_to_milliseconds() {
        assert_eq!(duration_to_poll_ms(Duration::ZERO), 0);
        assert_eq!(duration_to_poll_ms(Duration::from_nanos(1)), 1);
        assert_eq!(duration_to_poll_ms(Duration::from_micros(1_500)), 2);
        assert_eq!(duration_to_poll_ms(Duration::from_millis(5)), 5);
    }

    #[cfg(unix)]
    #[test]
    fn wake_pipe_wakes_poll() {
        let wake = WakePipe::new().unwrap();
        let reactor = Mutex::new(ReactorState::new());
        let started = Instant::now();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            wake.wake();
            wake
        });
        let wake = handle.join().unwrap();
        // Run the real wait against a local pipe to check wakeup latency.
        // The thread above already wrote to the pipe, so this returns quickly.
        let events = wait_for_events(&reactor, Some(&wake), Duration::from_secs(1));
        assert!(events.woken);
        assert!(started.elapsed() < Duration::from_millis(500));
    }
}
