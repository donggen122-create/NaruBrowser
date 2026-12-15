//! `naru-pdf-text.exe`: reads the text of one PDF for the browser process
//! and ends (`naru_browser::agent_rt::pdf`, the module `child`).
//!
//! The browser starts it without a window, inside a job object that limits
//! its memory, with a pipe as its standard output. It opens the one file it
//! is given, for reading. It opens no window, no profile and no connection.
//! It must never run the desktop or profile initialization path.

use std::alloc::{GlobalAlloc, Layout, System};

/// The allocator of the system, with one difference: when there is no more
/// memory to get, this process ends with an exit code of its own
/// (`OUT_OF_MEMORY_EXIT`). The job of the browser allows this process only
/// so much memory, and a PDF that unpacks without measure runs into that.
/// The browser tells this end from a crash by the exit code. Without this
/// the runtime would abort, which looks like any other crash and calls up
/// the error reporting of Windows.
struct OrEnd;

// SAFETY: every call is handed to the allocator of the system unchanged; a
// null pointer is never returned to the caller.
unsafe impl GlobalAlloc for OrEnd {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let memory = unsafe { System.alloc(layout) };
        if memory.is_null() {
            naru_browser::agent_rt::pdf::out_of_memory();
        }
        memory
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let memory = unsafe { System.alloc_zeroed(layout) };
        if memory.is_null() {
            naru_browser::agent_rt::pdf::out_of_memory();
        }
        memory
    }

    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let memory = unsafe { System.realloc(old, layout, size) };
        if memory.is_null() {
            naru_browser::agent_rt::pdf::out_of_memory();
        }
        memory
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        unsafe { System.dealloc(memory, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: OrEnd = OrEnd;

fn main() -> std::process::ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--naru-image-sanitize")
    {
        return naru_browser::ai::claude_image::helper_main();
    }
    naru_browser::agent_rt::pdf::helper_main()
}
