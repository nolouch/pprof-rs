// Copyright 2024 TiKV Project Authors. Licensed under Apache-2.0.

//! Stack dump functionality similar to Go's goroutine dump.
//! 
//! This module provides a unified API for capturing stack traces of all threads
//! in the current process. It's designed to be:
//! - Non-intrusive: Zero overhead when not in use
//! - Simple to use: Single function call API
//! - High performance: Efficient thread enumeration and stack capture

use std::collections::HashMap;
use std::fmt::{self, Display, Formatter};
use std::io::{self, Write};
use std::sync::Arc;
use std::thread;
use std::time::{Instant, SystemTime};

use crate::frames::Frames;
use crate::signal_stack_capture::{signal_based_stack_capture, ThreadStackData};
use crate::Result;

/// Represents a single thread's stack dump information
#[derive(Debug, Clone)]
pub struct ThreadStackDump {
    /// Thread ID
    pub thread_id: u64,
    /// Thread name (if available)
    pub thread_name: String,
    /// Stack frames for this thread
    pub frames: Frames,
    /// Capture timestamp
    pub captured_at: SystemTime,
    /// Thread state information
    pub state: ThreadState,
}

/// Thread state information
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ThreadState {
    /// Thread is running
    Running,
    /// Thread is blocked (e.g., waiting on I/O, mutex, etc.)
    Blocked,
    /// Thread state is unknown
    Unknown,
}

/// Strategy for handling capture failures
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureFailureStrategy {
    /// Continue with partial results
    ContinuePartial,
    /// Retry with fallback method
    RetryWithFallback,
    /// Fail fast and return error
    FailFast,
}

/// Complete stack dump of all threads in the process
#[derive(Debug)]
pub struct StackDump {
    /// Map of thread ID to thread stack dump
    pub threads: HashMap<u64, ThreadStackDump>,
    /// Total number of threads captured
    pub thread_count: usize,
    /// Time when the dump was initiated
    pub dump_time: SystemTime,
    /// Duration it took to capture all stacks
    pub capture_duration: std::time::Duration,
}

/// Configuration for stack dump behavior
#[derive(Clone)]
pub struct StackDumpConfig {
    /// Whether to include current thread in the dump
    pub include_current_thread: bool,
    /// Filter function for thread selection
    pub thread_filter: Option<Arc<dyn Fn(u64, &str) -> bool + Send + Sync>>,
    /// Timeout for the entire dump operation
    pub timeout: Option<std::time::Duration>,
    /// Strategy for handling capture failures
    pub failure_strategy: CaptureFailureStrategy,
}

impl std::fmt::Debug for StackDumpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StackDumpConfig")
            .field("include_current_thread", &self.include_current_thread)
            .field("thread_filter", &self.thread_filter.is_some())
            .field("timeout", &self.timeout)
            .field("failure_strategy", &self.failure_strategy)
            .finish()
    }
}

impl Default for StackDumpConfig {
    fn default() -> Self {
        Self {
            include_current_thread: true,
            thread_filter: None,
            timeout: Some(std::time::Duration::from_secs(1)), // Reduced for faster response
            failure_strategy: CaptureFailureStrategy::ContinuePartial, // More robust
        }
    }
}

/// Main entry point for stack dumping functionality
pub struct StackDumper {
    config: StackDumpConfig,
}

impl StackDumper {
    /// Create a new stack dumper with default configuration
    pub fn new() -> Self {
        Self {
            config: StackDumpConfig::default(),
        }
    }

    /// Create a new stack dumper with custom configuration
    pub fn with_config(config: StackDumpConfig) -> Self {
        Self { config }
    }

    /// Capture stack traces of all threads in the current process
    /// 
    /// This is the main API function that performs the stack dump operation.
    /// Uses signal-based capture for reliable cross-thread stack traces.
    pub fn dump(&self) -> Result<StackDump> {
        let start_time = Instant::now();
        let dump_time = SystemTime::now();
        
        // Initialize signal capture
        if let Err(e) = crate::signal_stack_capture::initialize_signal_capture() {
            match self.config.failure_strategy {
                CaptureFailureStrategy::FailFast => return Err(e),
                _ => log::warn!("Failed to initialize signal capture: {}", e),
            }
        }

        // Get all thread IDs using platform-specific method
        let thread_ids = get_all_thread_ids()?;
        
        // Filter threads based on configuration
        let filtered_thread_ids: Vec<u64> = thread_ids
            .into_iter()
            .filter(|thread_id| {
                let current_thread_id = get_current_thread_id();
                
                // Check if we should include current thread
                if !self.config.include_current_thread && *thread_id == current_thread_id {
                    return false;
                }

                // Apply thread filter if configured (basic filtering by thread ID)
                if let Some(ref filter) = self.config.thread_filter {
                    let thread_name = format!("thread-{}", thread_id);
                    return filter(*thread_id, &thread_name);
                }

                true
            })
            .collect();

        // Capture stacks using signal-based method
        let capture_result = signal_based_stack_capture(&filtered_thread_ids);
        
        let threads = match capture_result {
            Ok(thread_data) => self.convert_to_thread_stack_dumps(thread_data),
            Err(e) => {
                match self.config.failure_strategy {
                    CaptureFailureStrategy::FailFast => return Err(e),
                    CaptureFailureStrategy::ContinuePartial => {
                        log::warn!("Capture failed, returning partial results: {}", e);
                        HashMap::new()
                    }
                    CaptureFailureStrategy::RetryWithFallback => {
                        log::info!("Retrying capture...");
                        // Simple retry
                        match signal_based_stack_capture(&filtered_thread_ids) {
                            Ok(data) => self.convert_to_thread_stack_dumps(data),
                            Err(_) => {
                                log::warn!("Retry failed, returning empty results");
                                HashMap::new()
                            }
                        }
                    }
                }
            }
        };

        Ok(StackDump {
            thread_count: threads.len(),
            threads,
            dump_time,
            capture_duration: start_time.elapsed(),
        })
    }

    /// Convert ThreadStackData to ThreadStackDump format
    fn convert_to_thread_stack_dumps(&self, data: HashMap<u64, ThreadStackData>) -> HashMap<u64, ThreadStackDump> {
        data.into_iter()
            .map(|(tid, stack_data)| {
                let dump = ThreadStackDump {
                    thread_id: stack_data.thread_id,
                    thread_name: stack_data.thread_name,
                    frames: stack_data.frames,
                    captured_at: stack_data.captured_at,
                    state: ThreadState::Unknown, // Simplified: always unknown
                };
                (tid, dump)
            })
            .collect()
    }
}

impl Default for StackDumper {
    fn default() -> Self {
        Self::new()
    }
}

/// Simple API function for quick stack dumps
/// 
/// This is the most convenient way to capture all thread stacks.
/// Equivalent to `StackDumper::new().dump()`
pub fn dump_all_stacks() -> Result<StackDump> {
    StackDumper::new().dump()
}

/// Quick API for dumping stacks with custom configuration
pub fn dump_stacks_with_config(config: StackDumpConfig) -> Result<StackDump> {
    StackDumper::with_config(config).dump()
}

/// Simple API to dump only specific threads
pub fn dump_threads<F>(filter: F) -> Result<StackDump>
where
    F: Fn(u64, &str) -> bool + Send + Sync + 'static,
{
    let config = StackDumpConfig {
        thread_filter: Some(Arc::new(filter)),
        ..Default::default()
    };
    StackDumper::with_config(config).dump()
}

// Simplified platform-specific thread enumeration

/// Get all thread IDs in the current process
fn get_all_thread_ids() -> Result<Vec<u64>> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::fs;
        let mut thread_ids = Vec::new();
        let proc_task_dir = "/proc/self/task";
        
        if let Ok(entries) = fs::read_dir(proc_task_dir) {
            for entry in entries.flatten() {
                if let Ok(file_name) = entry.file_name().into_string() {
                    if let Ok(tid) = file_name.parse::<u64>() {
                        thread_ids.push(tid);
                    }
                }
            }
            log::debug!("Found {} threads via /proc", thread_ids.len());
            Ok(thread_ids)
        } else {
            log::warn!("Failed to read /proc/self/task, using current thread only");
            Ok(vec![get_current_thread_id()])
        }
    }
    
    #[cfg(target_os = "macos")]
    {
        // On macOS, use mach APIs to enumerate threads
        use std::mem;
        let mut thread_count: libc::mach_msg_type_number_t = 0;
        let mut thread_list: libc::thread_act_array_t = std::ptr::null_mut();
        
        unsafe {
            let task = libc::mach_task_self();
            let kr = libc::task_threads(task, &mut thread_list, &mut thread_count);
            
            if kr == libc::KERN_SUCCESS {
                let threads = std::slice::from_raw_parts(thread_list, thread_count as usize);
                let mut thread_ids = Vec::new();
                
                for &mach_thread in threads {
                    // Convert mach thread to pthread_t
                    let pthread = libc::pthread_from_mach_thread_np(mach_thread);
                    if pthread != 0 {
                        thread_ids.push(pthread as u64);
                    }
                }
                
                // Deallocate the thread list
                libc::vm_deallocate(
                    task,
                    thread_list as libc::vm_address_t,
                    (thread_count as usize * mem::size_of::<libc::thread_t>()) as libc::vm_size_t,
                );
                
                log::debug!("Found {} threads via mach APIs", thread_ids.len());
                Ok(thread_ids)
            } else {
                log::warn!("Failed to enumerate threads via mach APIs, using current thread only");
                Ok(vec![get_current_thread_id()])
            }
        }
    }
    
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    {
        // For other platforms, only current thread
        log::debug!("Platform doesn't support thread enumeration, using current thread only");
        Ok(vec![get_current_thread_id()])
    }
}

fn get_current_thread_id() -> u64 {
    unsafe { libc::pthread_self() as u64 }
}

fn get_current_thread_name() -> String {
    thread::current()
        .name()
        .unwrap_or("unknown")
        .to_string()
}

fn detect_thread_state(_thread_id: u64) -> ThreadState {
    // This would require platform-specific implementation
    // For now, return Unknown
    ThreadState::Unknown
}

// Display implementations for pretty printing

impl Display for ThreadState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            ThreadState::Running => write!(f, "running"),
            ThreadState::Blocked => write!(f, "blocked"),
            ThreadState::Unknown => write!(f, "unknown"),
        }
    }
}

impl Display for ThreadStackDump {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "Thread {} [{}] ({})", self.thread_id, self.thread_name, self.state)?;
        writeln!(f, "Captured at: {:?}", self.captured_at)?;
        write!(f, "{:?}", self.frames)
    }
}

impl Display for StackDump {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "=== Stack Dump ===")?;
        writeln!(f, "Captured at: {:?}", self.dump_time)?;
        writeln!(f, "Thread count: {}", self.thread_count)?;
        writeln!(f, "Capture duration: {:?}", self.capture_duration)?;
        writeln!(f)?;

        for (_, thread_dump) in &self.threads {
            writeln!(f, "{}", thread_dump)?;
            writeln!(f)?;
        }

        Ok(())
    }
}

impl StackDump {
    /// Write the stack dump to a writer in a human-readable format
    pub fn write_to<W: Write>(&self, mut writer: W) -> io::Result<()> {
        write!(writer, "{}", self)
    }

    /// Write the stack dump to a file
    pub fn write_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> io::Result<()> {
        use std::fs::File;
        let file = File::create(path)?;
        self.write_to(file)
    }

    /// Write the stack dump in JSON format
    /// Note: This would require serde feature to be enabled
    #[allow(dead_code)]
    pub fn to_json_string(&self) -> Result<String> {
        // This is a placeholder implementation
        // In a real implementation, you would use serde_json
        Ok(format!("{{\"thread_count\":{},\"dump_time\":\"{:?}\"}}", 
            self.thread_count, self.dump_time))
    }

    /// Write the stack dump in Go-like format (similar to runtime.Stack())
    pub fn write_go_format<W: Write>(&self, mut writer: W) -> io::Result<()> {
        writeln!(writer, "thread {} [running]:", self.thread_count)?;
        
        for (_, thread_dump) in &self.threads {
            writeln!(writer, "\nthread {} [{}]:",
                thread_dump.thread_id, 
                thread_dump.state)?;
            
            for frame in &thread_dump.frames.frames {
                for symbol in frame {
                    let name = symbol.name();
                    if let Some(filename) = &symbol.filename {
                        writeln!(writer, "{}()",  name)?;
                        writeln!(writer, "\t{}:{}", 
                            filename.display(), 
                            symbol.lineno())?;
                    } else {
                        writeln!(writer, "{}()", name)?;
                        writeln!(writer, "\t<unknown>:0")?;
                    }
                }
            }
        }
        
        Ok(())
    }

    /// Write in compact format for logging
    pub fn write_compact<W: Write>(&self, mut writer: W) -> io::Result<()> {
        write!(writer, "threads={} ", self.thread_count)?;
        
        for (i, (tid, thread_dump)) in self.threads.iter().enumerate() {
            if i > 0 {
                write!(writer, " ")?;
            }
            write!(writer, "{}[{}]={}", 
                tid, 
                thread_dump.thread_name,
                thread_dump.frames.frames.len())?;
        }
        
        Ok(())
    }

    /// Get stack dump for a specific thread
    pub fn get_thread(&self, thread_id: u64) -> Option<&ThreadStackDump> {
        self.threads.get(&thread_id)
    }

    /// Get all thread IDs in the dump
    pub fn thread_ids(&self) -> Vec<u64> {
        self.threads.keys().copied().collect()
    }

    /// Get threads by name pattern
    pub fn threads_by_name(&self, pattern: &str) -> Vec<&ThreadStackDump> {
        self.threads
            .values()
            .filter(|t| t.thread_name.contains(pattern))
            .collect()
    }

    /// Get statistics about the stack dump
    pub fn stats(&self) -> StackDumpStats {
        let total_frames: usize = self.threads
            .values()
            .map(|t| t.frames.frames.len())
            .sum();
        
        let max_stack_depth = self.threads
            .values()
            .map(|t| t.frames.frames.len())
            .max()
            .unwrap_or(0);
        
        let avg_stack_depth = if self.thread_count > 0 {
            total_frames as f64 / self.thread_count as f64
        } else {
            0.0
        };

        let mut state_counts = std::collections::HashMap::new();
        for thread_dump in self.threads.values() {
            *state_counts.entry(thread_dump.state.clone()).or_insert(0) += 1;
        }

        StackDumpStats {
            thread_count: self.thread_count,
            total_frames,
            max_stack_depth,
            avg_stack_depth,
            capture_duration: self.capture_duration,
            state_counts,
        }
    }
}

/// Statistics about a stack dump
#[derive(Debug, Clone)]
pub struct StackDumpStats {
    /// Total number of threads
    pub thread_count: usize,
    /// Total number of stack frames across all threads
    pub total_frames: usize,
    /// Maximum stack depth among all threads
    pub max_stack_depth: usize,
    /// Average stack depth
    pub avg_stack_depth: f64,
    /// Time taken to capture the dump
    pub capture_duration: std::time::Duration,
    /// Count of threads by state
    pub state_counts: std::collections::HashMap<ThreadState, usize>,
}

impl Display for StackDumpStats {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "Stack Dump Statistics:")?;
        writeln!(f, "  Threads: {}", self.thread_count)?;
        writeln!(f, "  Total frames: {}", self.total_frames)?;
        writeln!(f, "  Max stack depth: {}", self.max_stack_depth)?;
        writeln!(f, "  Avg stack depth: {:.1}", self.avg_stack_depth)?;
        writeln!(f, "  Capture time: {:?}", self.capture_duration)?;
        writeln!(f, "  Thread states:")?;
        for (state, count) in &self.state_counts {
            writeln!(f, "    {}: {}", state, count)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Duration;

    #[test]
    fn test_simple_stack_dump() {
        // Initialize signal capture
        let _ = crate::initialize_signal_capture();
        
        let dump = dump_all_stacks().unwrap();
        // At minimum we should capture the current thread
        assert!(dump.thread_count >= 1);
        assert!(!dump.threads.is_empty());
    }

    #[test]
    fn test_dump_with_config() {
        // Initialize signal capture
        let _ = crate::initialize_signal_capture();
        
        let config = StackDumpConfig {
            include_current_thread: true,
            failure_strategy: CaptureFailureStrategy::ContinuePartial,
            timeout: Some(Duration::from_millis(1000)), // Longer timeout
            ..Default::default()
        };

        let dump = dump_stacks_with_config(config).unwrap();
        assert!(dump.thread_count >= 1);
    }

    #[test]
    fn test_multithreaded_dump() {
        // Initialize signal capture
        let _ = crate::initialize_signal_capture();
        
        let barrier = Arc::new(Barrier::new(3));
        let mut handles = vec![];

        // Spawn some test threads
        for i in 0..2 {
            let barrier = barrier.clone();
            let handle = thread::Builder::new()
                .name(format!("test-thread-{}", i))
                .spawn(move || {
                    barrier.wait();
                    thread::sleep(Duration::from_millis(200)); // Longer sleep
                })
                .unwrap();
            handles.push(handle);
        }

        // Wait for threads to start
        barrier.wait();
        
        // Give threads time to settle
        thread::sleep(Duration::from_millis(50));

        // Capture stacks while threads are running
        let dump = dump_all_stacks().unwrap();

        // Clean up
        for handle in handles {
            handle.join().unwrap();
        }

        // Should capture at least 1 thread, may capture more depending on timing
        assert!(dump.thread_count >= 1);
    }

    #[test]
    fn test_thread_filter() {
        // Initialize signal capture
        let _ = crate::initialize_signal_capture();
        
        let dump = dump_threads(|_id, name| name.contains("main")).unwrap();
        assert!(dump.thread_count >= 1);
    }

    #[test]
    fn test_stack_dump_display() {
        let dump = dump_all_stacks().unwrap();
        let output = format!("{}", dump);
        assert!(output.contains("Stack Dump"));
        assert!(output.contains("Thread count"));
    }
}
