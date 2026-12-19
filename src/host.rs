//! What this machine can tell us about the programs that wrote the runs:
//! its name, and whether a process is still alive. Used to spot runs whose
//! program died without writing `run.end`.

/// This machine's host name, as emitters record it in `attrs.host`.
#[cfg(unix)]
pub fn hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length, and one byte is
    // held back so the name is always NUL-terminated.
    let ok = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) } == 0;
    let end = buffer.iter().position(|byte| *byte == 0)?;
    let name = std::str::from_utf8(&buffer[..end]).ok()?;
    (ok && !name.is_empty()).then(|| name.to_string())
}

/// Whether a process with this id exists on this machine.
#[cfg(unix)]
pub fn is_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; it only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    // "Not permitted" means it exists but belongs to someone else.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// On other systems the process can't be checked here, so runs are only
/// judged by how long they have been silent.
#[cfg(not(unix))]
pub fn hostname() -> Option<String> {
    None
}

#[cfg(not(unix))]
pub fn is_alive(_pid: u32) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn knows_its_own_process_and_name() {
        assert!(is_alive(std::process::id()));
        assert!(!is_alive(0));
        assert!(!is_alive(u32::MAX));
        // A child that has exited and been waited for is gone.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!is_alive(pid));
        assert!(hostname().is_some_and(|name| !name.is_empty()));
    }
}
