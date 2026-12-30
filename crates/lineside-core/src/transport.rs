//! The daemon's local socket: a Unix socket only the user can open, and a
//! lock so two daemons started at once cannot both bind it.

use anyhow::{Context, Result, anyhow};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type Stream = UnixStream;

pub fn connect_to(path: &Path, timeout: Option<Duration>) -> Result<Stream> {
    let s = Stream::connect(path).with_context(|| format!("cannot reach {}", path.display()))?;
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}

/// Connects to the Lineside daemon.
pub fn connect() -> Result<Stream> {
    let path = crate::paths::socket_path();
    connect_to(&path, None).map_err(|_| {
        anyhow!(
            "cannot reach the Lineside daemon at {} (start it with `lineside daemon`)",
            path.display()
        )
    })
}

pub fn daemon_alive() -> bool {
    connect().is_ok()
}

/// Blocks until the other end of `s` is closed. Reads nothing.
pub fn wait_hung_up(s: &Stream) {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd {
        fd: s.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: polls one descriptor `s` keeps open. A hangup is reported
    // whatever `events` asks for.
    while unsafe { libc::poll(&mut fd, 1, -1) } < 0 {
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Another daemon holds the lock. Not a failure: `lineside daemon` exits
/// with [`ALREADY_RUNNING`] so a systemd unit does not keep restarting it.
#[derive(Debug)]
pub struct AlreadyRunning(pub PathBuf);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a Lineside daemon is already running ({})",
            self.0.display()
        )
    }
}

impl std::error::Error for AlreadyRunning {}

/// The exit status of a daemon that found another one running (EX_TEMPFAIL);
/// `packaging/systemd/lineside.service` names it in
/// `RestartPreventExitStatus`.
pub const ALREADY_RUNNING: i32 = 75;

pub struct Listener {
    inner: UnixListener,
    /// Held for the daemon's lifetime; the system drops the lock if it dies.
    _lock: std::fs::File,
}

impl Listener {
    /// Takes the lock first: a daemon that cannot get it fails with
    /// [`AlreadyRunning`] and leaves the running one's socket alone.
    pub fn bind() -> Result<Listener> {
        let Some(lock) = Listener::lock()? else {
            return Err(AlreadyRunning(crate::paths::socket_path()).into());
        };
        Listener::bind_locked(lock)
    }

    /// The lock alone, for a daemon that must know it is the only one
    /// before it asks the bus for a name. `None` when another holds it.
    pub fn lock() -> Result<Option<std::fs::File>> {
        let dir = crate::paths::runtime_dir();
        crate::paths::private_dir(&dir)?;
        Ok(lock(&crate::paths::lock_path())?)
    }

    pub fn bind_locked(lock: std::fs::File) -> Result<Listener> {
        use std::os::unix::fs::PermissionsExt;
        let path = crate::paths::socket_path();
        let _ = std::fs::remove_file(&path);
        let inner =
            UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener { inner, _lock: lock })
    }

    pub fn accept(&self) -> std::io::Result<Stream> {
        self.inner.accept().map(|(s, _)| s)
    }
}

/// `flock` on the lock file; `None` when another daemon holds it.
fn lock(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: flock on a file descriptor we own.
    let locked = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    Ok(locked.then_some(f))
}
