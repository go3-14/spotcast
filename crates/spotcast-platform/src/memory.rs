//! Hands freed memory back to the system. See decision 11 in `docs/DECISIONS.md`.

/// Stops glibc from raising its mmap threshold as large blocks are freed. Without this,
/// model weights freed after a load stay on the heap, and the process keeps the memory.
/// Call it before any thread starts. A failure only costs memory, so it is ignored.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn return_freed_memory_to_system() {
    // SAFETY: mallopt only sets a tuning value of the C allocator. It reads and writes
    // no Rust memory, so calling it cannot break any Rust invariant.
    let _ = unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) };
}

/// Other systems manage their memory differently, so there is nothing to tune.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn return_freed_memory_to_system() {}

/// Gives free memory inside the C heap back to the system. Unloading the text model
/// leaves about 180 MB there in small blocks, which the mmap threshold does not cover.
/// It takes some milliseconds, so call it from a background thread after freeing a lot.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn trim_heap() {
    // SAFETY: malloc_trim only releases memory that the C allocator holds as free. It is
    // safe to call from any thread and does not touch memory that is in use.
    let _ = unsafe { libc::malloc_trim(0) };
}

/// Other systems manage their memory differently, so there is nothing to trim.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim_heap() {}
