//! What a process does when it is told to quit (SIGTERM, SIGINT, SIGHUP).

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicI32, Ordering};

/// The write end of the pipe a signal handler reports on.
static QUIT: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_quit(_: libc::c_int) {
    // SAFETY: write is async-signal-safe, and the pipe stays open.
    unsafe {
        libc::write(QUIT.load(Ordering::Relaxed), b"q".as_ptr().cast(), 1);
    }
}

/// Runs `then` on a thread of its own when this process is told to quit. A
/// handler, not a blocked signal: a daemon started from here would inherit
/// the mask.
pub fn when_told_to_quit(then: impl FnOnce() + Send + 'static) -> Result<()> {
    let mut fds = [0; 2];
    // SAFETY: a pipe into an array of two, and a handler that only writes.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error()).context("making a pipe");
        }
        QUIT.store(fds[1], Ordering::Relaxed);
        let handler = on_quit as extern "C" fn(libc::c_int);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, handler as libc::sighandler_t);
        }
    }
    std::thread::spawn(move || {
        let mut byte = 0u8;
        // SAFETY: reads one byte into one; a signal interrupts it at most.
        while unsafe { libc::read(fds[0], (&raw mut byte).cast(), 1) } < 0 {}
        then();
    });
    Ok(())
}
