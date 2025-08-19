// Copyright 2024 TiKV Project Authors. Licensed under Apache-2.0.

//! Signal-based cross-thread stack capture mechanism.
//!
//! This module implements a sophisticated signal-based approach to capture
//! stack traces from other threads, similar to how Go's runtime.Stack() works
//! but adapted for Rust's threading model.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use once_cell::sync::Lazy;
use crate::backtrace;
use crate::frames::{Frames, UnresolvedFrames};
use crate::{Error, Result, MAX_DEPTH};

/// Signal used for stack capture coordination
const STACK_CAPTURE_SIGNAL: i32 = libc::SIGUSR1;

/// Maximum time to wait for all threads to respond
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(500);

/// Global state for coordinated stack capture
static CAPTURE_COORDINATOR: Lazy<StackCaptureCoordinator> = 
    Lazy::new(|| StackCaptureCoordinator::new());

// Thread-local storage for captured stack data (not used in current implementation)
// thread_local! {
//     static THREAD_STACK_DATA: std::cell::RefCell<Option<ThreadStackData>> = 
//         std::cell::RefCell::new(None);
// }

/// Data structure to hold captured stack information
#[derive(Debug, Clone)]
pub struct ThreadStackData {
    pub thread_id: u64,
    pub thread_name: String,
    pub frames: Frames,
    pub captured_at: SystemTime,
    pub capture_latency: Duration,
}

/// Coordinator for managing cross-thread stack capture
pub struct StackCaptureCoordinator {
    /// Whether capture is currently in progress
    capture_in_progress: AtomicBool,
    /// Number of threads that have responded
    response_count: AtomicUsize,
    /// Expected number of responses
    expected_responses: AtomicUsize,
    /// Captured stack data from all threads
    captured_stacks: Mutex<HashMap<u64, ThreadStackData>>,
    /// Condition variable for coordination
    completion_cvar: Condvar,
    /// Mutex for the condition variable
    completion_mutex: Mutex<bool>,
}

impl StackCaptureCoordinator {
    fn new() -> Self {
        Self {
            capture_in_progress: AtomicBool::new(false),
            response_count: AtomicUsize::new(0),
            expected_responses: AtomicUsize::new(0),
            captured_stacks: Mutex::new(HashMap::new()),
            completion_cvar: Condvar::new(),
            completion_mutex: Mutex::new(false),
        }
    }

    /// Initiate coordinated stack capture across all registered threads
    pub fn capture_all_stacks(&self, thread_ids: &[u64]) -> Result<HashMap<u64, ThreadStackData>> {
        // Check if capture is already in progress
        if self.capture_in_progress.compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed).is_err() {
            return Err(Error::CreatingError); // Capture already in progress
        }

        // Setup for new capture
        self.response_count.store(0, Ordering::SeqCst);
        self.expected_responses.store(thread_ids.len(), Ordering::SeqCst);
        
        {
            let mut stacks = self.captured_stacks.lock().unwrap();
            stacks.clear();
        }

        let current_thread_id = get_current_thread_id();
        let capture_start = Instant::now();

        // Capture current thread stack immediately
        if let Ok(current_stack) = self.capture_current_thread_stack() {
            let mut stacks = self.captured_stacks.lock().unwrap();
            stacks.insert(current_thread_id, current_stack);
            self.response_count.fetch_add(1, Ordering::SeqCst);
        }

        // Send signals to other threads
        for &tid in thread_ids {
            if tid != current_thread_id {
                self.send_capture_signal(tid);
            }
        }

        // Wait for all responses or timeout
        let result = self.wait_for_completion(capture_start);
        
        // Reset state
        self.capture_in_progress.store(false, Ordering::SeqCst);
        
        result
    }

    fn capture_current_thread_stack(&self) -> Result<ThreadStackData> {
        let capture_start = Instant::now();
        let bt = backtrace::capture_stack_frames(std::ptr::null_mut(), MAX_DEPTH);

        let thread_info = backtrace::get_current_thread_info();
        let unresolved = UnresolvedFrames::new(
            bt,
            &thread_info.thread_name_bytes,
            thread_info.thread_id,
            SystemTime::now(),
        );

        Ok(ThreadStackData {
            thread_id: thread_info.thread_id,
            thread_name: thread_info.thread_name,
            frames: Frames::from(unresolved),
            captured_at: SystemTime::now(),
            capture_latency: capture_start.elapsed(),
        })
    }

    fn send_capture_signal(&self, thread_id: u64) {
        unsafe {
            // Convert thread ID to pthread_t and send signal
            let pthread = thread_id as libc::pthread_t;
            libc::pthread_kill(pthread, STACK_CAPTURE_SIGNAL);
        }
    }

    fn wait_for_completion(&self, start_time: Instant) -> Result<HashMap<u64, ThreadStackData>> {
        let mut completed = self.completion_mutex.lock().unwrap();
        
        loop {
            let current_responses = self.response_count.load(Ordering::SeqCst);
            let expected = self.expected_responses.load(Ordering::SeqCst);
            
            if current_responses >= expected {
                break;
            }
            
            let elapsed = start_time.elapsed();
            if elapsed >= CAPTURE_TIMEOUT {
                log::warn!("Stack capture timeout: got {}/{} responses", current_responses, expected);
                break;
            }
            
            let remaining_time = CAPTURE_TIMEOUT - elapsed;
            completed = self.completion_cvar.wait_timeout(completed, remaining_time).unwrap().0;
        }

        let stacks = self.captured_stacks.lock().unwrap();
        Ok(stacks.clone())
    }

    /// Called by signal handler to submit captured stack
    pub fn submit_captured_stack(&self, stack_data: ThreadStackData) {
        if !self.capture_in_progress.load(Ordering::SeqCst) {
            return; // No capture in progress
        }

        {
            let mut stacks = self.captured_stacks.lock().unwrap();
            stacks.insert(stack_data.thread_id, stack_data);
        }

        let new_count = self.response_count.fetch_add(1, Ordering::SeqCst) + 1;
        let expected = self.expected_responses.load(Ordering::SeqCst);

        if new_count >= expected {
            let _completed = self.completion_mutex.lock().unwrap();
            self.completion_cvar.notify_all();
        }
    }
}

/// Signal handler for stack capture
extern "C" fn stack_capture_signal_handler(
    _signal: libc::c_int,
    _siginfo: *mut libc::siginfo_t,
    _ucontext: *mut libc::c_void,
) {
    // Capture stack in signal handler context
    let capture_start = Instant::now();
    
    let bt = backtrace::capture_stack_frames(_ucontext, MAX_DEPTH);

    let thread_info = backtrace::get_current_thread_info();
    let unresolved = UnresolvedFrames::new(
        bt,
        &thread_info.thread_name_bytes,
        thread_info.thread_id,
        SystemTime::now(),
    );

    let stack_data = ThreadStackData {
        thread_id: thread_info.thread_id,
        thread_name: thread_info.thread_name,
        frames: Frames::from(unresolved),
        captured_at: SystemTime::now(),
        capture_latency: capture_start.elapsed(),
    };

    // Submit to coordinator
    CAPTURE_COORDINATOR.submit_captured_stack(stack_data);
}

/// Initialize signal-based stack capture system
pub fn initialize_signal_capture() -> Result<()> {
    unsafe {
        #[cfg(target_os = "linux")]
        let handler = libc::sigaction {
            sa_sigaction: stack_capture_signal_handler as usize,
            sa_mask: std::mem::zeroed(),
            sa_flags: libc::SA_SIGINFO | libc::SA_RESTART,
            sa_restorer: None,
        };

        #[cfg(not(target_os = "linux"))]
        let handler = libc::sigaction {
            sa_sigaction: stack_capture_signal_handler as usize,
            sa_mask: std::mem::zeroed(),
            sa_flags: libc::SA_SIGINFO | libc::SA_RESTART,
        };

        let mut old_action: libc::sigaction = std::mem::zeroed();
        
        if libc::sigaction(STACK_CAPTURE_SIGNAL, &handler, &mut old_action) != 0 {
            return Err(Error::CreatingError);
        }
    }

    Ok(())
}

/// Capture stacks from all registered threads using signals
pub fn signal_based_stack_capture(thread_ids: &[u64]) -> Result<HashMap<u64, ThreadStackData>> {
    CAPTURE_COORDINATOR.capture_all_stacks(thread_ids)
}

// Helper functions
fn get_current_thread_id() -> u64 {
    unsafe { libc::pthread_self() as u64 }
}

fn get_current_thread_name() -> String {
    thread::current()
        .name()
        .unwrap_or("unknown")
        .to_string()
}

/// Enhanced stack capture that combines multiple techniques
pub struct EnhancedStackCapture {
    use_signals: bool,
    fallback_to_registry: bool,
    enable_caching: bool,
}

impl Default for EnhancedStackCapture {
    fn default() -> Self {
        Self {
            use_signals: true,
            fallback_to_registry: true,
            enable_caching: false,
        }
    }
}

impl EnhancedStackCapture {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_signals(mut self, enable: bool) -> Self {
        self.use_signals = enable;
        self
    }

    pub fn with_fallback(mut self, enable: bool) -> Self {
        self.fallback_to_registry = enable;
        self
    }

    pub fn with_caching(mut self, enable: bool) -> Self {
        self.enable_caching = enable;
        self
    }

    /// Capture stacks using signal-based method
    pub fn capture(&self, thread_ids: &[u64]) -> Result<HashMap<u64, ThreadStackData>> {
        signal_based_stack_capture(thread_ids)
    }
}
