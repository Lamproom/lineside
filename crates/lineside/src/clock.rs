//! A wait until a time of day. A condition variable's timeout counts time
//! awake, so after a night suspended the lamp still showed yesterday's
//! count; a timer on the wall clock is due the moment the machine resumes,
//! and says so when the clock is set.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub struct Clock {
    timer: OwnedFd,
    wake: OwnedFd,
}

fn owned(fd: libc::c_int) -> std::io::Result<OwnedFd> {
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor the caller just made and nobody else holds.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Clock {
    pub fn new() -> std::io::Result<Clock> {
        // SAFETY: both only make a descriptor.
        unsafe {
            Ok(Clock {
                timer: owned(libc::timerfd_create(
                    libc::CLOCK_REALTIME,
                    libc::TFD_CLOEXEC | libc::TFD_NONBLOCK,
                ))?,
                wake: owned(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK))?,
            })
        }
    }

    /// Ends a wait early: the time waited for has moved.
    pub fn changed(&self) {
        let one = 1u64;
        // SAFETY: writes eight bytes to an eventfd we own.
        unsafe {
            libc::write(self.wake.as_raw_fd(), (&raw const one).cast(), 8);
        }
    }

    /// Waits until `at` (Unix ms). False when [`Clock::changed`] ended it;
    /// true when it is time, or when the clock was set.
    pub fn wait_until(&self, at: u64) -> bool {
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: (at / 1000) as libc::time_t,
                tv_nsec: ((at % 1000) * 1_000_000) as libc::c_long,
            },
        };
        let mut fds = [&self.timer, &self.wake].map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: a timer, two descriptors and an eight-byte buffer we own.
        unsafe {
            libc::timerfd_settime(
                self.timer.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &spec,
                std::ptr::null_mut(),
            );
            while libc::poll(fds.as_mut_ptr(), 2, -1) < 0 {}
            let mut n = 0u64;
            if fds[1].revents != 0 {
                libc::read(self.wake.as_raw_fd(), (&raw mut n).cast(), 8);
            }
            if fds[0].revents == 0 {
                return false;
            }
            libc::read(self.timer.as_raw_fd(), (&raw mut n).cast(), 8);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lineside_core::now_ms;

    #[test]
    fn waits_for_a_time_or_a_change() {
        let c = Clock::new().unwrap();
        let start = now_ms();
        assert!(c.wait_until(start + 60));
        assert!(now_ms() >= start + 59);
        assert!(c.wait_until(start), "a time gone by is due now");
        c.changed();
        assert!(!c.wait_until(start + 60_000));
    }
}
