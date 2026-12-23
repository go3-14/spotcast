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

/// Caps how much address space this process may use, in bytes. A child program calls
/// it first thing, so that a file which makes it allocate without end fails inside the
/// child instead of taking the laptop's memory. The cap can only be lowered, never
/// raised, and it counts virtual memory, which is never less than the memory in use.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn limit_address_space(bytes: u64) -> std::io::Result<()> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes into the struct that is passed to it, which is ours.
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut current) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let cap = (bytes as libc::rlim_t).min(current.rlim_cur);
    let limit = libc::rlimit {
        rlim_cur: cap,
        rlim_max: cap,
    };
    // SAFETY: setrlimit only changes this process's resource limit. It reads the struct
    // that is passed to it and touches no Rust memory.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Other systems have no such limit that is set here, so the cap is not applied. Tracked
/// in issue #38.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_address_space(_bytes: u64) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;

    const HELPER: &str = "SPOTCAST_MEMORY_HELPER";

    /// The flag is set in a helper process, so the test runner keeps its own. The helper is
    /// this same test, started with an environment variable.
    #[test]
    #[allow(unsafe_code)]
    fn a_process_that_makes_itself_not_dumpable_reads_back_zero() {
        if std::env::var_os(HELPER).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "a_process_that_makes_itself_not_dumpable_reads_back_zero",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(HELPER, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        // SAFETY: PR_GET_DUMPABLE only reads the flag. It takes plain integers.
        let before = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
        assert_eq!(before, 1, "the test process starts dumpable");
        make_not_dumpable().unwrap();
        let after = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
        assert_eq!(after, 0);
    }

    /// The cap is set in a helper process, so the test runner keeps its memory. The
    /// helper is this same test, started with an environment variable.
    #[test]
    fn the_address_space_cap_refuses_a_large_allocation() {
        if std::env::var_os(HELPER).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "the_address_space_cap_refuses_a_large_allocation",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(HELPER, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        limit_address_space(512 << 20).unwrap();
        let mut big: Vec<u8> = Vec::new();
        assert!(big.try_reserve_exact(1 << 30).is_err());
        let mut small: Vec<u8> = Vec::new();
        assert!(small.try_reserve_exact(64 << 20).is_ok());
    }
}

/// Stops this process from writing a core dump, and from being traced by other users'
/// processes. A child that reads a user's file must not leave the file's contents in a
/// dump, which a crash handler such as systemd-coredump would keep. It is called first
/// thing by the PDF children, before the cap of `limit_address_space`. Setting this flag
/// is what stops the dump: the core size limit is not always honored, for example when
/// the core pattern is a pipe.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn make_not_dumpable() -> std::io::Result<()> {
    // SAFETY: prctl with PR_SET_DUMPABLE only sets a flag of this process. It takes plain
    // integers and touches no Rust memory.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Other systems have no such flag here, so nothing is changed. Tracked in issue #38.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn make_not_dumpable() -> std::io::Result<()> {
    Ok(())
}
