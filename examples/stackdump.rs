// Copyright 2024 TiKV Project Authors. Licensed under Apache-2.0.

//! Stack dump example - Go-like goroutine dump for Rust threads.
//! 
//! This example demonstrates the simplified stack dump functionality
//! that can capture stack traces of all threads in the current process.

use pprof::{dump_all_stacks, CaptureFailureStrategy, StackDumpConfig, StackDumper};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

/// Simulate some work with nested function calls
#[inline(never)]
fn deep_work_level_3() {
    thread::sleep(Duration::from_millis(100));
}

#[inline(never)]
fn deep_work_level_2() {
    deep_work_level_3();
}

#[inline(never)]
fn deep_work_level_1() {
    deep_work_level_2();
}

/// Worker thread function that performs some computation
fn worker_thread(thread_id: usize, barrier: Arc<Barrier>, work_counter: Arc<Mutex<usize>>) {
    // Wait for all threads to be ready
    barrier.wait();
    
    println!("Worker thread {} started", thread_id);
    
    for i in 0..5 {
        println!("Worker {} iteration {}", thread_id, i);
        
        // Do some nested work to create interesting stack traces
        deep_work_level_1();
        
        // Update shared counter
        {
            let mut counter = work_counter.lock().unwrap();
            *counter += 1;
        }
        
        thread::sleep(Duration::from_millis(50));
    }
    
    println!("Worker thread {} finished", thread_id);
}



fn main() {
    println!("🚀 Stack Dump Example - Go-like goroutine dump for Rust");
    println!("======================================================\n");

    // Example 1: Basic usage
    println!("1. Simple single-thread dump:");
    match dump_all_stacks() {
        Ok(dump) => {
            println!("✅ Captured {} threads in {:?}", 
                dump.thread_count, dump.capture_duration);
            
            for (tid, thread_dump) in &dump.threads {
                println!("   Thread {}: {} - {} frames", 
                    tid, thread_dump.thread_name, thread_dump.frames.frames.len());
            }
        }
        Err(e) => eprintln!("❌ Failed: {}", e),
    }
    println!();

    // Example 2: Multi-threaded scenario
    println!("2. Multi-threaded stack dump:");
    
    let num_workers = 2;
    let barrier = Arc::new(Barrier::new(num_workers + 1));
    let work_counter = Arc::new(Mutex::new(0));
    let mut handles = vec![];

    // Spawn worker threads
    for i in 0..num_workers {
        let barrier = barrier.clone();
        let work_counter = work_counter.clone();
        let handle = thread::Builder::new()
            .name(format!("worker-{}", i))
            .spawn(move || {
                worker_thread(i, barrier, work_counter);
            })
            .unwrap();
        handles.push(handle);
    }

    // Wait for threads to start
    barrier.wait();
    thread::sleep(Duration::from_millis(50));

    // Capture all thread stacks
    match dump_all_stacks() {
        Ok(dump) => {
            println!("✅ Multi-thread dump: {} threads in {:?}", 
                dump.thread_count, dump.capture_duration);
            
            for (tid, thread_dump) in &dump.threads {
                println!("   Thread {}: {} [{}] - {} frames", 
                    tid, thread_dump.thread_name, thread_dump.state,
                    thread_dump.frames.frames.len());
            }
        }
        Err(e) => eprintln!("❌ Failed: {}", e),
    }
    println!();

    // Example 3: Custom configuration
    println!("3. Custom configuration:");
    let config = StackDumpConfig {
        failure_strategy: CaptureFailureStrategy::ContinuePartial,
        timeout: Some(Duration::from_millis(100)),
        ..Default::default()
    };

    match StackDumper::with_config(config).dump() {
        Ok(dump) => {
            println!("✅ Custom config dump: {} threads", dump.thread_count);
        }
        Err(e) => eprintln!("❌ Failed: {}", e),
    }

    // Wait for worker threads to complete
    for handle in handles {
        handle.join().unwrap();
    }

    let final_count = *work_counter.lock().unwrap();
    println!("📊 Total work completed: {}", final_count);
    println!("\n🎉 Example completed!");
}

