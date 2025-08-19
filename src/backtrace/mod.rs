// Copyright 2022 TiKV Project Authors. Licensed under Apache-2.0.

use libc::c_void;
use std::path::PathBuf;
use smallvec::SmallVec;

pub trait Symbol: Sized {
    fn name(&self) -> Option<Vec<u8>>;
    fn addr(&self) -> Option<*mut c_void>;
    fn lineno(&self) -> Option<u32>;
    fn filename(&self) -> Option<PathBuf>;
}

impl Symbol for backtrace::Symbol {
    fn name(&self) -> Option<Vec<u8>> {
        self.name().map(|name| name.as_bytes().to_vec())
    }

    fn addr(&self) -> Option<*mut libc::c_void> {
        self.addr()
    }

    fn lineno(&self) -> Option<u32> {
        self.lineno()
    }

    fn filename(&self) -> Option<std::path::PathBuf> {
        self.filename().map(|filename| filename.to_owned())
    }
}

pub trait Frame: Sized + Clone {
    type S: Symbol;

    fn resolve_symbol<F: FnMut(&Self::S)>(&self, cb: F);

    #[allow(dead_code)]
    fn symbol_address(&self) -> *mut c_void;

    #[allow(dead_code)]
    fn ip(&self) -> usize;
}

pub trait Trace {
    type Frame;

    fn trace<F: FnMut(&Self::Frame) -> bool>(_: *mut libc::c_void, cb: F)
    where
        Self: Sized;
}

#[cfg(not(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ),
    any(feature = "frame-pointer", feature = "framehop-unwinder")
)))]
mod backtrace_rs;
#[cfg(not(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ),
    any(feature = "frame-pointer", feature = "framehop-unwinder")
)))]
pub use backtrace_rs::Trace as TraceImpl;

#[cfg(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ),
    feature = "frame-pointer"
))]
pub mod frame_pointer;
#[cfg(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ),
    feature = "frame-pointer"
))]
pub use frame_pointer::Trace as TraceImpl;

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64",),
    any(target_os = "linux", target_os = "macos",),
    feature = "framehop-unwinder"
))]
pub mod framehop_unwinder;

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64",),
    any(target_os = "linux", target_os = "macos",),
    feature = "framehop-unwinder"
))]
pub use framehop_unwinder::Trace as TraceImpl;

/// Utility function to capture stack frames with unified logic
/// This can be used by both profiler and stackdump modules
pub fn capture_stack_frames(
    ucontext: *mut c_void,
    max_depth: usize,
) -> SmallVec<[<TraceImpl as Trace>::Frame; crate::MAX_DEPTH]> {
    let mut bt: SmallVec<[<TraceImpl as Trace>::Frame; crate::MAX_DEPTH]> = 
        SmallVec::with_capacity(max_depth.min(crate::MAX_DEPTH));
    let mut index = 0;

    TraceImpl::trace(ucontext, |frame| {
        if index < max_depth.min(crate::MAX_DEPTH) {
            bt.push(frame.clone());
            index += 1;
            true
        } else {
            false
        }
    });

    bt
}

/// Common thread information structure
#[derive(Debug, Clone)]
pub struct ThreadInfo {
    pub thread_id: u64,
    pub thread_name: String,
    pub thread_name_bytes: [u8; crate::MAX_THREAD_NAME],
}

/// Utility function to get current thread information
/// This can be used by both profiler and stackdump modules
pub fn get_current_thread_info() -> ThreadInfo {
    let current_thread = unsafe { libc::pthread_self() };
    let mut name_bytes = [0; crate::MAX_THREAD_NAME];
    
    // Get thread name using pthread_getname_np
    unsafe {
        let name_ptr = name_bytes.as_mut_ptr() as *mut libc::c_char;
        #[cfg(target_os = "macos")]
        libc::pthread_getname_np(current_thread, name_ptr, crate::MAX_THREAD_NAME);
        #[cfg(target_os = "linux")]
        libc::pthread_getname_np(current_thread, name_ptr, crate::MAX_THREAD_NAME);
    }
    
    // Convert to String, handling potential non-UTF8 names
    let name_str = unsafe {
        let name_ptr = name_bytes.as_ptr() as *const libc::c_char;
        std::ffi::CStr::from_ptr(name_ptr)
            .to_string_lossy()
            .into_owned()
    };
    
    // Fallback to Rust thread name if system name is empty
    let final_name = if name_str.is_empty() || name_str == "\0" {
        std::thread::current()
            .name()
            .unwrap_or("unknown")
            .to_string()
    } else {
        name_str
    };
    
    ThreadInfo {
        thread_id: current_thread as u64,
        thread_name: final_name,
        thread_name_bytes: name_bytes,
    }
}

/// Unified stack frame data structure
/// This can be used across profiler, stackdump, and other modules
#[derive(Debug, Clone)]
pub struct StackFrameData {
    /// The captured stack frames
    pub frames: SmallVec<[<TraceImpl as Trace>::Frame; crate::MAX_DEPTH]>,
    /// Thread information
    pub thread_info: ThreadInfo,
    /// When the stack was captured
    pub timestamp: std::time::SystemTime,
    /// Time taken to capture the stack
    pub capture_duration: std::time::Duration,
}

impl StackFrameData {
    /// Create a new StackFrameData
    pub fn new(
        frames: SmallVec<[<TraceImpl as Trace>::Frame; crate::MAX_DEPTH]>,
        thread_info: ThreadInfo,
        timestamp: std::time::SystemTime,
        capture_duration: std::time::Duration,
    ) -> Self {
        Self {
            frames,
            thread_info,
            timestamp,
            capture_duration,
        }
    }
    
    /// Capture stack frames for the current thread
    pub fn capture_current_thread() -> Self {
        let capture_start = std::time::Instant::now();
        let frames = capture_stack_frames(std::ptr::null_mut(), crate::MAX_DEPTH);
        let thread_info = get_current_thread_info();
        let timestamp = std::time::SystemTime::now();
        let capture_duration = capture_start.elapsed();
        
        Self::new(frames, thread_info, timestamp, capture_duration)
    }
    
    /// Capture stack frames with a given context (e.g., from signal handler)
    pub fn capture_with_context(ucontext: *mut libc::c_void) -> Self {
        let capture_start = std::time::Instant::now();
        let frames = capture_stack_frames(ucontext, crate::MAX_DEPTH);
        let thread_info = get_current_thread_info();
        let timestamp = std::time::SystemTime::now();
        let capture_duration = capture_start.elapsed();
        
        Self::new(frames, thread_info, timestamp, capture_duration)
    }
    
    /// Get the thread ID
    pub fn thread_id(&self) -> u64 {
        self.thread_info.thread_id
    }
    
    /// Get the thread name
    pub fn thread_name(&self) -> &str {
        &self.thread_info.thread_name
    }
    
    /// Get the number of frames
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
    
    /// Check if the stack is empty
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}
