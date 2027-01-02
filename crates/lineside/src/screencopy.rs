//! Native Wayland screen capture through `ext-image-copy-capture-v1`, falling
//! back to `zwlr-screencopy-v1`.
//!
//! Grabs every advertised `wl_output` into an anonymous shared-memory buffer,
//! applies `Y_INVERT` (for `zwlr-screencopy-v1`) and all eight
//! `wl_output::Transform` orientations, composites all outputs into the
//! combined logical bounding box at the highest output scale (matching
//! `grim -t ppm`), and writes a binary PPM atomically.

use anyhow::{Context, Result, anyhow, bail};
use lineside_core::geom::{self, Rect};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
    ext_image_copy_capture_session_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelFormat {
    Xrgb8888,
    Argb8888,
    Xbgr8888,
    Abgr8888,
    Xrgb2101010,
    Argb2101010,
    Xbgr2101010,
    Abgr2101010,
    Bgr888,
    Rgb888,
}

impl PixelFormat {
    fn from_wl_shm(fmt: WEnum<wl_shm::Format>) -> Option<Self> {
        match fmt {
            WEnum::Value(wl_shm::Format::Xrgb8888) => Some(Self::Xrgb8888),
            WEnum::Value(wl_shm::Format::Argb8888) => Some(Self::Argb8888),
            WEnum::Value(wl_shm::Format::Xbgr8888) => Some(Self::Xbgr8888),
            WEnum::Value(wl_shm::Format::Abgr8888) => Some(Self::Abgr8888),
            WEnum::Value(wl_shm::Format::Xrgb2101010) => Some(Self::Xrgb2101010),
            WEnum::Value(wl_shm::Format::Argb2101010) => Some(Self::Argb2101010),
            WEnum::Value(wl_shm::Format::Xbgr2101010) => Some(Self::Xbgr2101010),
            WEnum::Value(wl_shm::Format::Abgr2101010) => Some(Self::Abgr2101010),
            WEnum::Value(wl_shm::Format::Bgr888) => Some(Self::Bgr888),
            WEnum::Value(wl_shm::Format::Rgb888) => Some(Self::Rgb888),
            _ => None,
        }
    }

    fn to_wl_shm(self) -> wl_shm::Format {
        match self {
            Self::Xrgb8888 => wl_shm::Format::Xrgb8888,
            Self::Argb8888 => wl_shm::Format::Argb8888,
            Self::Xbgr8888 => wl_shm::Format::Xbgr8888,
            Self::Abgr8888 => wl_shm::Format::Abgr8888,
            Self::Xrgb2101010 => wl_shm::Format::Xrgb2101010,
            Self::Argb2101010 => wl_shm::Format::Argb2101010,
            Self::Xbgr2101010 => wl_shm::Format::Xbgr2101010,
            Self::Abgr2101010 => wl_shm::Format::Abgr2101010,
            Self::Bgr888 => wl_shm::Format::Bgr888,
            Self::Rgb888 => wl_shm::Format::Rgb888,
        }
    }

    fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Xrgb8888
            | Self::Argb8888
            | Self::Xbgr8888
            | Self::Abgr8888
            | Self::Xrgb2101010
            | Self::Argb2101010
            | Self::Xbgr2101010
            | Self::Abgr2101010 => 4,
            Self::Bgr888 | Self::Rgb888 => 3,
        }
    }

    #[inline]
    fn decode_rgb(self, px: &[u8]) -> [u8; 3] {
        match self {
            // Little-endian [31:0] A/x:R:G:B -> bytes [B, G, R, A/x].
            Self::Xrgb8888 | Self::Argb8888 => [px[2], px[1], px[0]],
            // Little-endian [31:0] A/x:B:G:R -> bytes [R, G, B, A/x].
            Self::Xbgr8888 | Self::Abgr8888 => [px[0], px[1], px[2]],
            // Little-endian 2:10:10:10 [31:0] A/x:R:G:B.
            Self::Xrgb2101010 | Self::Argb2101010 => {
                let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                [
                    ((v >> 22) & 0xff) as u8,
                    ((v >> 12) & 0xff) as u8,
                    ((v >> 2) & 0xff) as u8,
                ]
            }
            // Little-endian 2:10:10:10 [31:0] A/x:B:G:R.
            Self::Xbgr2101010 | Self::Abgr2101010 => {
                let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                [
                    ((v >> 2) & 0xff) as u8,
                    ((v >> 12) & 0xff) as u8,
                    ((v >> 22) & 0xff) as u8,
                ]
            }
            // Little-endian [23:0] R:G:B -> bytes [B, G, R].
            Self::Rgb888 => [px[2], px[1], px[0]],
            // Little-endian [23:0] B:G:R -> bytes [R, G, B].
            Self::Bgr888 => [px[0], px[1], px[2]],
        }
    }
}

#[derive(Debug, Clone)]
struct OutputInfo {
    proxy: wl_output::WlOutput,
    name: Option<String>,
    wl_pos: (i32, i32),
    wl_mode_size: Option<(i32, i32)>,
    wl_scale: i32,
    transform: wl_output::Transform,
    xdg_pos: Option<(i32, i32)>,
    xdg_size: Option<(i32, i32)>,
    xdg_name: Option<String>,
}

impl OutputInfo {
    fn new(proxy: wl_output::WlOutput) -> Self {
        Self {
            proxy,
            name: None,
            wl_pos: (0, 0),
            wl_mode_size: None,
            wl_scale: 1,
            transform: wl_output::Transform::Normal,
            xdg_pos: None,
            xdg_size: None,
            xdg_name: None,
        }
    }

    fn resolved_name(&self) -> Option<&str> {
        self.name.as_deref().or(self.xdg_name.as_deref())
    }

    fn logical_rect(&self, monitors: &[geom::Monitor]) -> Option<Rect> {
        if let (Some((x, y)), Some((w, h))) = (self.xdg_pos, self.xdg_size)
            && w > 0
            && h > 0
        {
            return Some(Rect::new(x, y, w, h));
        }
        if let Some(name) = self.resolved_name()
            && let Some(m) = monitors.iter().find(|m| m.name == name)
            && !m.rect.is_empty()
        {
            return Some(m.rect);
        }
        let (pw, ph) = self.wl_mode_size?;
        if pw <= 0 || ph <= 0 {
            return None;
        }
        let (rw, rh) = oriented_size(pw as u32, ph as u32, self.transform);
        let scale = self.wl_scale.max(1) as f64;
        Some(Rect::new(
            self.wl_pos.0,
            self.wl_pos.1,
            (rw as f64 / scale).round().max(1.0) as i32,
            (rh as f64 / scale).round().max(1.0) as i32,
        ))
    }
}

#[derive(Debug, Clone, Copy)]
struct ShmOffer {
    format: PixelFormat,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Debug, Default)]
struct FrameState {
    offers: Vec<ShmOffer>,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

#[derive(Debug, Default, Clone)]
struct ExtConstraints {
    size: Option<(u32, u32)>,
    shm_formats: Vec<PixelFormat>,
}

#[derive(Debug, Default)]
struct ExtSessionState {
    pending: ExtConstraints,
    committed: Option<ExtConstraints>,
    generation: u64,
    stopped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtFailure {
    Unknown,
    BufferConstraints,
    Stopped,
}

#[derive(Debug)]
struct ExtFrameState {
    transform: wl_output::Transform,
    ready: bool,
    failed: Option<ExtFailure>,
}

impl Default for ExtFrameState {
    fn default() -> Self {
        Self {
            transform: wl_output::Transform::Normal,
            ready: false,
            failed: None,
        }
    }
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    outputs: Vec<OutputInfo>,
    xdg_outputs: Vec<zxdg_output_v1::ZxdgOutputV1>,
    frame: FrameState,
    ext_session_id: u64,
    ext_session: ExtSessionState,
    ext_frame_id: u64,
    ext_frame: ExtFrameState,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_shm::WlShm,
        _event: wl_shm::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_shm_pool::WlShmPool,
        _event: wl_shm_pool::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_buffer::WlBuffer,
        _event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, std::sync::Arc<std::sync::atomic::AtomicBool>> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_callback::WlCallback,
        event: wl_callback::Event,
        done: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            done.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_EXT_ATTEMPTS: usize = 3;

fn dispatch_until(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
    mut ready: impl FnMut(&State) -> bool,
) -> Result<()> {
    queue
        .dispatch_pending(state)
        .context("dispatching Wayland events")?;
    while !ready(state) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            bail!("Wayland screencopy timed out");
        }
        if let Err(e) = conn.flush()
            && !matches!(&e, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
        {
            return Err(anyhow!("Wayland flush failed: {e}"));
        }
        let Some(guard) = queue.prepare_read() else {
            queue
                .dispatch_pending(state)
                .context("dispatching Wayland events")?;
            continue;
        };
        let mut pfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let wait_ms = rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        // SAFETY: polling one valid pollfd entry owned for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if rc < 0 {
            drop(guard);
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            bail!("Wayland poll failed: {err}");
        }
        if rc == 0 {
            drop(guard);
            bail!("Wayland screencopy timed out");
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            && (pfd.revents & libc::POLLIN) == 0
        {
            drop(guard);
            bail!("Wayland connection closed during screencopy");
        }
        match guard.read() {
            Ok(_) => {}
            Err(WaylandError::Io(io)) if io.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(anyhow!("Wayland read failed: {e}")),
        }
        queue
            .dispatch_pending(state)
            .context("dispatching Wayland events")?;
    }
    Ok(())
}

fn roundtrip_deadline(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    qh: &QueueHandle<State>,
    deadline: Instant,
) -> Result<()> {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _cb = conn.display().sync(qh, std::sync::Arc::clone(&done));
    dispatch_until(conn, queue, state, deadline, |_| {
        done.load(std::sync::atomic::Ordering::Acquire)
    })
}

impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        _event: zwlr_screencopy_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1, ()>
    for State
{
    fn event(
        _state: &mut Self,
        _proxy: &ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        _event: ext_output_image_capture_source_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        _event: ext_image_capture_source_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
        _event: ext_image_copy_capture_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, u64> for State {
    fn event(
        state: &mut Self,
        _proxy: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if *id != state.ext_session_id {
            return;
        }
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.ext_session.pending.size = Some((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                if let Some(format) = PixelFormat::from_wl_shm(format) {
                    state.ext_session.pending.shm_formats.push(format);
                }
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                state.ext_session.committed = Some(std::mem::take(&mut state.ext_session.pending));
                state.ext_session.generation += 1;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.ext_session.stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, u64> for State {
    fn event(
        state: &mut Self,
        _proxy: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if *id != state.ext_frame_id {
            return;
        }
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                state.ext_frame.transform = match transform {
                    WEnum::Value(t) => t,
                    WEnum::Unknown(_) => wl_output::Transform::Normal,
                };
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                state.ext_frame.ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                state.ext_frame.failed = Some(match reason {
                    WEnum::Value(
                        ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints,
                    ) => ExtFailure::BufferConstraints,
                    WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Stopped) => {
                        ExtFailure::Stopped
                    }
                    _ => ExtFailure::Unknown,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &zxdg_output_manager_v1::ZxdgOutputManagerV1,
        _event: zxdg_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                out.wl_pos = (x, y);
                out.transform = match transform {
                    WEnum::Value(t) => t,
                    WEnum::Unknown(_) => wl_output::Transform::Normal,
                };
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                let is_current = match flags {
                    WEnum::Value(f) => f.contains(wl_output::Mode::Current),
                    WEnum::Unknown(v) => (v & 1) != 0,
                };
                if is_current || out.wl_mode_size.is_none() {
                    out.wl_mode_size = Some((width, height));
                }
            }
            wl_output::Event::Scale { factor } => {
                out.wl_scale = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                out.name = Some(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _proxy: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        idx: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                out.xdg_pos = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                out.xdg_size = Some((width, height));
            }
            zxdg_output_v1::Event::Name { name } => {
                out.xdg_name = Some(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let Some(format) = PixelFormat::from_wl_shm(format) {
                    state.frame.offers.push(ShmOffer {
                        format,
                        width,
                        height,
                        stride,
                    });
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                state.frame.buffer_done = true;
            }
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                state.frame.y_invert = match flags {
                    WEnum::Value(f) => f.bits() & 1 != 0,
                    WEnum::Unknown(v) => v & 1 != 0,
                };
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.frame.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.frame.failed = true;
            }
            _ => {}
        }
    }
}

struct MmapGuard {
    ptr: *mut libc::c_void,
    len: usize,
}

impl MmapGuard {
    fn create(len: usize) -> Result<(OwnedFd, Self)> {
        if len == 0 {
            bail!("zero-sized screencopy buffer");
        }
        // SAFETY: memfd_create with a static NUL-terminated name returns a new fd or -1.
        let raw_fd =
            unsafe { libc::memfd_create(c"lineside-screencopy".as_ptr(), libc::MFD_CLOEXEC) };
        if raw_fd < 0 {
            return Err(std::io::Error::last_os_error()).context("memfd_create");
        }
        // SAFETY: raw_fd is newly created and owned uniquely by us.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let trunc_len = i64::try_from(len).context("screencopy buffer size overflow")?;
        // SAFETY: ftruncate on our own memfd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), trunc_len) } != 0 {
            return Err(std::io::Error::last_os_error()).context("ftruncate screencopy buffer");
        }
        // SAFETY: mmap of a valid memfd of size `len`.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap screencopy buffer");
        }
        Ok((fd, Self { ptr, len }))
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: mapping is valid and readable for `self.len` bytes until Drop.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for MmapGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` come from a successful `mmap`.
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

struct CapturedOutput {
    logical: Rect,
    scale_hint: f64,
    format: PixelFormat,
    width: u32,
    height: u32,
    stride: u32,
    transform: wl_output::Transform,
    y_invert: bool,
    pixels: Vec<u8>,
}

fn oriented_size(bw: u32, bh: u32, transform: wl_output::Transform) -> (u32, u32) {
    match transform {
        wl_output::Transform::_90
        | wl_output::Transform::_270
        | wl_output::Transform::Flipped90
        | wl_output::Transform::Flipped270 => (bh, bw),
        _ => (bw, bh),
    }
}

/// Maps an upright output pixel `(ux, uy)` to `(bx, by)` in the raw buffer
/// after undoing `transform` and `y_invert`.
#[inline]
fn map_to_buffer(
    ux: u32,
    uy: u32,
    bw: u32,
    bh: u32,
    transform: wl_output::Transform,
    y_invert: bool,
) -> (u32, u32) {
    let (bx, by) = match transform {
        wl_output::Transform::Normal => (ux, uy),
        wl_output::Transform::_90 => (uy, bh - 1 - ux),
        wl_output::Transform::_180 => (bw - 1 - ux, bh - 1 - uy),
        wl_output::Transform::_270 => (bw - 1 - uy, ux),
        wl_output::Transform::Flipped => (bw - 1 - ux, uy),
        wl_output::Transform::Flipped90 => (uy, ux),
        wl_output::Transform::Flipped180 => (ux, bh - 1 - uy),
        wl_output::Transform::Flipped270 => (bw - 1 - uy, bh - 1 - ux),
        _ => (ux, uy),
    };
    let mem_y = if y_invert { bh - 1 - by } else { by };
    (bx, mem_y)
}

/// Blits one captured output into its target rectangle inside an RGB canvas.
#[allow(clippy::too_many_arguments)]
fn blit_output(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    dst: Rect,
    src: &[u8],
    bw: u32,
    bh: u32,
    stride: u32,
    format: PixelFormat,
    transform: wl_output::Transform,
    y_invert: bool,
) {
    if bw == 0 || bh == 0 || dst.is_empty() || canvas_w == 0 || canvas_h == 0 {
        return;
    }
    let (up_w, up_h) = oriented_size(bw, bh, transform);
    if up_w == 0 || up_h == 0 {
        return;
    }
    let bpp = format.bytes_per_pixel();
    let stride = stride as usize;
    let x0 = dst.x.max(0) as u32;
    let y0 = dst.y.max(0) as u32;
    let x1 = dst.right().clamp(0, canvas_w as i32) as u32;
    let y1 = dst.bottom().clamp(0, canvas_h as i32) as u32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let dw = dst.w as u32;
    let dh = dst.h as u32;
    let same_size = dw == up_w && dh == up_h;
    for cy in y0..y1 {
        let local_y = (cy as i32 - dst.y) as u32;
        let uy = if same_size {
            local_y
        } else {
            ((u64::from(local_y) * u64::from(up_h)) / u64::from(dh)).min(u64::from(up_h - 1)) as u32
        };
        let row_dst = cy as usize * canvas_w as usize;
        for cx in x0..x1 {
            let local_x = (cx as i32 - dst.x) as u32;
            let ux = if same_size {
                local_x
            } else {
                ((u64::from(local_x) * u64::from(up_w)) / u64::from(dw)).min(u64::from(up_w - 1))
                    as u32
            };
            let (bx, by) = map_to_buffer(ux, uy, bw, bh, transform, y_invert);
            let src_off = by as usize * stride + bx as usize * bpp;
            let dst_off = (row_dst + cx as usize) * 3;
            let rgb = format.decode_rgb(&src[src_off..src_off + bpp]);
            canvas[dst_off..dst_off + 3].copy_from_slice(&rgb);
        }
    }
}

fn composite(
    outputs: &[CapturedOutput],
    monitors: &[geom::Monitor],
) -> Result<(u32, u32, Vec<u8>)> {
    let bounds = outputs
        .iter()
        .fold(Rect::default(), |acc, o| acc.union(&o.logical));
    if bounds.is_empty() {
        bail!("compositor outputs have empty bounds");
    }
    let max_scale = outputs
        .iter()
        .map(|o| {
            // The compositor's own scale: the logical width is rounded, and at
            // 1.5 a scale worked out from it adds a row.
            if let Some(m) = monitors.iter().find(|m| m.rect == o.logical) {
                return m.scale.max(1.0);
            }
            let (up_w, _) = oriented_size(o.width, o.height, o.transform);
            let derived = if o.logical.w > 0 {
                up_w as f64 / o.logical.w as f64
            } else {
                o.scale_hint
            };
            derived.max(1.0)
        })
        .fold(1.0f64, f64::max);
    // Keep the exact desk aspect when matching monitor rects were supplied.
    let desk_bounds = monitors
        .iter()
        .fold(Rect::default(), |acc, m| acc.union(&m.rect));
    let target_bounds = if !desk_bounds.is_empty() {
        desk_bounds
    } else {
        bounds
    };
    let canvas_w = (target_bounds.w as f64 * max_scale).round().max(1.0) as u32;
    let canvas_h = (target_bounds.h as f64 * max_scale).round().max(1.0) as u32;
    let total = (canvas_w as usize)
        .checked_mul(canvas_h as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow!("captured desk canvas too large"))?;
    let mut canvas = vec![0u8; total];
    for o in outputs {
        let rx0 = ((o.logical.x - target_bounds.x) as f64 * max_scale).round() as i32;
        let ry0 = ((o.logical.y - target_bounds.y) as f64 * max_scale).round() as i32;
        let rx1 = ((o.logical.right() - target_bounds.x) as f64 * max_scale).round() as i32;
        let ry1 = ((o.logical.bottom() - target_bounds.y) as f64 * max_scale).round() as i32;
        let dst = Rect::new(rx0, ry0, (rx1 - rx0).max(0), (ry1 - ry0).max(0));
        blit_output(
            &mut canvas,
            canvas_w,
            canvas_h,
            dst,
            &o.pixels,
            o.width,
            o.height,
            o.stride,
            o.format,
            o.transform,
            o.y_invert,
        );
    }
    Ok((canvas_w, canvas_h, canvas))
}

fn write_ppm_atomic(out: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "frame.ppm".into());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = out.with_file_name(format!(".{name}.{}.{seq}.ppm.part", std::process::id()));
    let res = (|| -> Result<()> {
        let mut f =
            std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        let header = format!("P6\n{width} {height}\n255\n");
        f.write_all(header.as_bytes())?;
        f.write_all(rgb)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", out.display()));
    }
    Ok(())
}

/// Reports which native Wayland capture protocol the compositor advertises,
/// preferring `ext-image-copy-capture-v1` over `zwlr-screencopy-v1`.
pub fn protocol() -> Option<&'static str> {
    let conn = Connection::connect_to_env().ok()?;
    protocol_on(&conn)
}

fn protocol_on(conn: &Connection) -> Option<&'static str> {
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    if roundtrip_deadline(
        conn,
        &mut queue,
        &mut state,
        &qh,
        Instant::now() + Duration::from_secs(2),
    )
    .is_err()
    {
        return None;
    }
    let has_shm = state.globals.iter().any(|(_, i, _)| i == "wl_shm");
    if !has_shm {
        return None;
    }
    let has_ext_mgr = state
        .globals
        .iter()
        .any(|(_, i, _)| i == "ext_image_copy_capture_manager_v1");
    let has_ext_src = state
        .globals
        .iter()
        .any(|(_, i, _)| i == "ext_output_image_capture_source_manager_v1");
    if has_ext_mgr && has_ext_src {
        Some("ext-image-copy-capture-v1")
    } else if state
        .globals
        .iter()
        .any(|(_, i, _)| i == "zwlr_screencopy_manager_v1")
    {
        Some("zwlr-screencopy-v1")
    } else {
        None
    }
}

fn output_scale_hint(out: &OutputInfo, monitors: &[geom::Monitor]) -> f64 {
    out.resolved_name()
        .and_then(|name| monitors.iter().find(|m| m.name == name))
        .map(|m| m.scale)
        .filter(|s| *s > 0.0)
        .unwrap_or(out.wl_scale.max(1) as f64)
}

#[allow(clippy::too_many_arguments)]
fn capture_ext(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    qh: &QueueHandle<State>,
    registry: &wl_registry::WlRegistry,
    shm: &wl_shm::WlShm,
    ext_mgr_global: (u32, u32),
    ext_src_global: (u32, u32),
    monitors: &[geom::Monitor],
    deadline: Instant,
) -> Result<Vec<CapturedOutput>> {
    let ext_mgr: ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1 =
        registry.bind(ext_mgr_global.0, ext_mgr_global.1, qh, ());
    let output_source_mgr: ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 =
        registry.bind(ext_src_global.0, ext_src_global.1, qh, ());

    let res = (|| -> Result<Vec<CapturedOutput>> {
        let mut captured = Vec::with_capacity(state.outputs.len());
        for idx in 0..state.outputs.len() {
            let logical = match state.outputs[idx].logical_rect(monitors) {
                Some(r) if !r.is_empty() => r,
                _ => continue,
            };
            let scale_hint = output_scale_hint(&state.outputs[idx], monitors);

            state.ext_session_id += 1;
            let session_id = state.ext_session_id;
            state.ext_session = ExtSessionState::default();
            let source = output_source_mgr.create_source(&state.outputs[idx].proxy, qh, ());
            let session = ext_mgr.create_session(
                &source,
                ext_image_copy_capture_manager_v1::Options::empty(),
                qh,
                session_id,
            );

            let out_res = (|| -> Result<CapturedOutput> {
                dispatch_until(conn, queue, state, deadline, |s| {
                    s.ext_session.stopped || s.ext_session.committed.is_some()
                })
                .context("waiting for image-copy-capture constraints")?;
                if state.ext_session.stopped {
                    bail!("image-copy-capture session stopped before sending constraints");
                }

                for attempt in 0..MAX_EXT_ATTEMPTS {
                    let used_gen = state.ext_session.generation;
                    let constraints =
                        state.ext_session.committed.as_ref().ok_or_else(|| {
                            anyhow!("image-copy-capture session sent no constraints")
                        })?;
                    let (width, height) = constraints
                        .size
                        .ok_or_else(|| anyhow!("image-copy-capture session sent no buffer_size"))?;
                    let w_i32 = i32::try_from(width)
                        .ok()
                        .filter(|&w| w > 0)
                        .ok_or_else(|| anyhow!("invalid image-copy-capture width {width}"))?;
                    let h_i32 = i32::try_from(height)
                        .ok()
                        .filter(|&h| h > 0)
                        .ok_or_else(|| anyhow!("invalid image-copy-capture height {height}"))?;
                    let format = constraints
                        .shm_formats
                        .iter()
                        .copied()
                        .next()
                        .ok_or_else(|| anyhow!("compositor offered no supported wl_shm format"))?;
                    let min_stride = (width as usize)
                        .checked_mul(format.bytes_per_pixel())
                        .ok_or_else(|| anyhow!("image-copy-capture width overflow"))?;
                    let stride = min_stride
                        .checked_add(3)
                        .map(|n| n & !3)
                        .ok_or_else(|| anyhow!("image-copy-capture stride overflow"))?;
                    let stride_i32 =
                        i32::try_from(stride).context("image-copy-capture stride exceeds i32")?;
                    let stride_u32 =
                        u32::try_from(stride).context("image-copy-capture stride exceeds u32")?;
                    let byte_len = stride
                        .checked_mul(height as usize)
                        .ok_or_else(|| anyhow!("image-copy-capture buffer size overflow"))?;
                    let pool_size =
                        i32::try_from(byte_len).context("image-copy-capture pool exceeds i32")?;

                    let (fd, mapping) = MmapGuard::create(byte_len)?;
                    let pool = shm.create_pool(fd.as_fd(), pool_size, qh, ());
                    let buffer =
                        pool.create_buffer(0, w_i32, h_i32, stride_i32, format.to_wl_shm(), qh, ());
                    state.ext_frame_id += 1;
                    let frame_id = state.ext_frame_id;
                    state.ext_frame = ExtFrameState::default();
                    let frame = session.create_frame(qh, frame_id);
                    frame.attach_buffer(&buffer);
                    frame.damage_buffer(0, 0, w_i32, h_i32);
                    frame.capture();

                    let wait_res = dispatch_until(conn, queue, state, deadline, |s| {
                        s.ext_frame.ready || s.ext_frame.failed.is_some() || s.ext_session.stopped
                    });
                    let succeeded =
                        wait_res.is_ok() && state.ext_frame.ready && !state.ext_session.stopped;
                    let frame_transform = state.ext_frame.transform;
                    let failure = state.ext_frame.failed;
                    let stopped = state.ext_session.stopped;
                    let pixels = if succeeded {
                        mapping.as_slice().to_vec()
                    } else {
                        Vec::new()
                    };

                    frame.destroy();
                    buffer.destroy();
                    pool.destroy();
                    drop(mapping);
                    drop(fd);

                    wait_res.context("waiting for image-copy-capture frame")?;
                    if succeeded {
                        return Ok(CapturedOutput {
                            logical,
                            scale_hint,
                            format,
                            width,
                            height,
                            stride: stride_u32,
                            transform: frame_transform,
                            y_invert: false,
                            pixels,
                        });
                    }
                    if stopped || failure == Some(ExtFailure::Stopped) {
                        bail!("image-copy-capture session stopped during capture");
                    }
                    let has_retry = attempt + 1 < MAX_EXT_ATTEMPTS;
                    match failure {
                        Some(ExtFailure::BufferConstraints) if has_retry => {
                            if state.ext_session.generation == used_gen {
                                dispatch_until(conn, queue, state, deadline, |s| {
                                    s.ext_session.generation > used_gen || s.ext_session.stopped
                                })
                                .context("waiting for updated image-copy-capture constraints")?;
                            }
                            if state.ext_session.stopped {
                                bail!(
                                    "image-copy-capture session stopped while updating constraints"
                                );
                            }
                            continue;
                        }
                        Some(ExtFailure::Unknown) if has_retry => continue,
                        Some(ExtFailure::BufferConstraints) => {
                            bail!("image-copy-capture buffer constraints kept changing")
                        }
                        _ => bail!("compositor reported image-copy-capture frame failure"),
                    }
                }
                bail!("image-copy-capture failed after {MAX_EXT_ATTEMPTS} attempts")
            })();

            session.destroy();
            source.destroy();
            captured.push(out_res?);
        }
        if captured.is_empty() {
            bail!("no outputs captured via ext-image-copy-capture-v1");
        }
        Ok(captured)
    })();

    ext_mgr.destroy();
    output_source_mgr.destroy();
    res
}

#[allow(clippy::too_many_arguments)]
fn capture_wlr(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    qh: &QueueHandle<State>,
    registry: &wl_registry::WlRegistry,
    shm: &wl_shm::WlShm,
    wlr_mgr_global: (u32, u32),
    monitors: &[geom::Monitor],
    deadline: Instant,
) -> Result<Vec<CapturedOutput>> {
    let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 =
        registry.bind(wlr_mgr_global.0, wlr_mgr_global.1, qh, ());
    let need_buffer_done = manager.version() >= 3;

    let res = (|| -> Result<Vec<CapturedOutput>> {
        let mut captured = Vec::with_capacity(state.outputs.len());
        for idx in 0..state.outputs.len() {
            let logical = match state.outputs[idx].logical_rect(monitors) {
                Some(r) if !r.is_empty() => r,
                _ => continue,
            };
            let transform = state.outputs[idx].transform;
            let scale_hint = output_scale_hint(&state.outputs[idx], monitors);

            state.frame = FrameState::default();
            let frame = manager.capture_output(0, &state.outputs[idx].proxy, qh, ());
            if let Err(e) = dispatch_until(conn, queue, state, deadline, |s| {
                s.frame.failed
                    || if need_buffer_done {
                        s.frame.buffer_done
                    } else {
                        !s.frame.offers.is_empty()
                    }
            }) {
                frame.destroy();
                return Err(e.context("waiting for screencopy buffer info"));
            }
            if state.frame.failed {
                frame.destroy();
                bail!("compositor failed screencopy capture");
            }
            let Some(offer) = state.frame.offers.iter().copied().next() else {
                frame.destroy();
                bail!("compositor offered no supported wl_shm format");
            };
            let min_stride = (offer.width as usize)
                .checked_mul(offer.format.bytes_per_pixel())
                .ok_or_else(|| anyhow!("screencopy width overflow"));
            let min_stride = match min_stride {
                Ok(v) => v,
                Err(e) => {
                    frame.destroy();
                    return Err(e);
                }
            };
            if offer.width == 0 || offer.height == 0 || (offer.stride as usize) < min_stride {
                frame.destroy();
                bail!(
                    "invalid screencopy buffer geometry {}x{} stride {}",
                    offer.width,
                    offer.height,
                    offer.stride
                );
            }
            let byte_len = match (offer.stride as usize).checked_mul(offer.height as usize) {
                Some(v) => v,
                None => {
                    frame.destroy();
                    bail!("screencopy buffer size overflow");
                }
            };
            let pool_size = match i32::try_from(byte_len) {
                Ok(v) => v,
                Err(e) => {
                    frame.destroy();
                    return Err(e).context("screencopy pool exceeds i32");
                }
            };

            let (fd, mapping) = match MmapGuard::create(byte_len) {
                Ok(v) => v,
                Err(e) => {
                    frame.destroy();
                    return Err(e);
                }
            };
            let pool = shm.create_pool(fd.as_fd(), pool_size, qh, ());
            let buffer = pool.create_buffer(
                0,
                offer.width as i32,
                offer.height as i32,
                offer.stride as i32,
                offer.format.to_wl_shm(),
                qh,
                (),
            );
            frame.copy(&buffer);
            let copy_res = dispatch_until(conn, queue, state, deadline, |s| {
                s.frame.ready || s.frame.failed
            });
            let failed = copy_res.is_err() || state.frame.failed;
            let y_invert = state.frame.y_invert;
            let pixels = if failed {
                Vec::new()
            } else {
                mapping.as_slice().to_vec()
            };
            frame.destroy();
            buffer.destroy();
            pool.destroy();
            drop(mapping);
            drop(fd);
            copy_res.context("waiting for screencopy frame")?;
            if failed {
                bail!("compositor reported screencopy frame failure");
            }
            captured.push(CapturedOutput {
                logical,
                scale_hint,
                format: offer.format,
                width: offer.width,
                height: offer.height,
                stride: offer.stride,
                transform,
                y_invert,
                pixels,
            });
        }
        if captured.is_empty() {
            bail!("no outputs captured via zwlr-screencopy-v1");
        }
        Ok(captured)
    })();

    manager.destroy();
    res
}

/// Captures the whole desk via `ext-image-copy-capture-v1` (or
/// `zwlr-screencopy-v1`), returning `Ok(false)` when Wayland or both capture
/// protocols are unavailable (so `auto` mode can fall back to `grim`).
pub fn try_grab(out: &Path, monitors: &[geom::Monitor]) -> Result<bool> {
    let Ok(conn) = Connection::connect_to_env() else {
        return Ok(false);
    };
    try_grab_on(&conn, out, monitors)
}

fn try_grab_on(conn: &Connection, out: &Path, monitors: &[geom::Monitor]) -> Result<bool> {
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    roundtrip_deadline(conn, &mut queue, &mut state, &qh, deadline)
        .context("reading Wayland globals")?;

    let shm_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "wl_shm")
        .map(|(n, _, v)| (*n, (*v).min(1)));
    let ext_mgr_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "ext_image_copy_capture_manager_v1")
        .map(|(n, _, v)| (*n, (*v).min(1)));
    let ext_src_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "ext_output_image_capture_source_manager_v1")
        .map(|(n, _, v)| (*n, (*v).min(1)));
    let wlr_mgr_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "zwlr_screencopy_manager_v1")
        .map(|(n, _, v)| (*n, (*v).min(3)));
    let ext_globals = ext_mgr_g.zip(ext_src_g);
    let Some((shm_name, shm_ver)) = shm_g else {
        return Ok(false);
    };
    if ext_globals.is_none() && wlr_mgr_g.is_none() {
        return Ok(false);
    }

    let shm: wl_shm::WlShm = registry.bind(shm_name, shm_ver, &qh, ());
    let xdg_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1> = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "zxdg_output_manager_v1")
        .map(|(n, _, v)| registry.bind(*n, (*v).min(3), &qh, ()));

    let output_globals: Vec<(u32, u32)> = state
        .globals
        .iter()
        .filter(|(_, i, _)| i == "wl_output")
        .map(|(n, _, v)| (*n, (*v).min(4)))
        .collect();
    if output_globals.is_empty() {
        bail!("compositor advertises no wl_output globals");
    }

    for (idx, (name, version)) in output_globals.into_iter().enumerate() {
        let proxy: wl_output::WlOutput = registry.bind(name, version, &qh, idx);
        state.outputs.push(OutputInfo::new(proxy));
    }
    let meta_res = (|| -> Result<()> {
        roundtrip_deadline(conn, &mut queue, &mut state, &qh, deadline)
            .context("reading wl_output metadata")?;

        if let Some(mgr) = &xdg_mgr {
            for (idx, o) in state.outputs.iter().enumerate() {
                let xdg = mgr.get_xdg_output(&o.proxy, &qh, idx);
                state.xdg_outputs.push(xdg);
            }
            roundtrip_deadline(conn, &mut queue, &mut state, &qh, deadline)
                .context("reading xdg_output metadata")?;
        }
        Ok(())
    })();

    let capture_res = meta_res.and_then(|()| {
        if let Some((ext_mgr_g, ext_src_g)) = ext_globals {
            match capture_ext(
                conn,
                &mut queue,
                &mut state,
                &qh,
                &registry,
                &shm,
                ext_mgr_g,
                ext_src_g,
                monitors,
                deadline,
            ) {
                Ok(c) => Ok(c),
                Err(ext_err) => {
                    if let Some(wlr_g) = wlr_mgr_g {
                        eprintln!(
                            "lineside: ext-image-copy-capture-v1 failed ({ext_err:#}); trying zwlr-screencopy-v1"
                        );
                        capture_wlr(
                            conn,
                            &mut queue,
                            &mut state,
                            &qh,
                            &registry,
                            &shm,
                            wlr_g,
                            monitors,
                            Instant::now() + CAPTURE_TIMEOUT,
                        )
                    } else {
                        Err(ext_err)
                    }
                }
            }
        } else {
            let wlr_g = wlr_mgr_g.expect("checked above");
            capture_wlr(
                conn, &mut queue, &mut state, &qh, &registry, &shm, wlr_g, monitors, deadline,
            )
        }
    });

    for xdg in state.xdg_outputs.drain(..) {
        xdg.destroy();
    }
    for o in state.outputs.drain(..) {
        if o.proxy.version() >= 3 {
            o.proxy.release();
        }
    }
    if let Some(mgr) = xdg_mgr {
        mgr.destroy();
    }
    let _ = conn.flush();

    let captured = capture_res?;
    let (canvas_w, canvas_h, canvas) = composite(&captured, monitors)?;
    write_ppm_atomic(out, canvas_w, canvas_h, &canvas)?;
    Ok(true)
}

/// Captures the whole desk via `ext-image-copy-capture-v1` or
/// `zwlr-screencopy-v1`, failing when neither is available.
pub fn grab(out: &Path, monitors: &[geom::Monitor]) -> Result<()> {
    if !try_grab(out, monitors)? {
        bail!(
            "neither ext-image-copy-capture-v1 nor zwlr-screencopy-v1 is available on this Wayland session"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_xrgb(rgb: [u8; 3]) -> [u8; 4] {
        [rgb[2], rgb[1], rgb[0], 0xff]
    }

    #[test]
    fn pixel_formats_decode_little_endian_rgb() {
        let target = [0x12, 0x34, 0x56];
        assert_eq!(
            PixelFormat::Xrgb8888.decode_rgb(&[0x56, 0x34, 0x12, 0x00]),
            target
        );
        assert_eq!(
            PixelFormat::Argb8888.decode_rgb(&[0x56, 0x34, 0x12, 0xff]),
            target
        );
        assert_eq!(
            PixelFormat::Xbgr8888.decode_rgb(&[0x12, 0x34, 0x56, 0x00]),
            target
        );
        assert_eq!(
            PixelFormat::Abgr8888.decode_rgb(&[0x12, 0x34, 0x56, 0xff]),
            target
        );
        assert_eq!(PixelFormat::Rgb888.decode_rgb(&[0x56, 0x34, 0x12]), target);
        assert_eq!(PixelFormat::Bgr888.decode_rgb(&[0x12, 0x34, 0x56]), target);
    }

    /// Reference forward transform: given raw buffer coord `(bx, by)` in a
    /// `bw x bh` buffer, returns the upright coordinate `(ux, uy)`.
    fn apply_forward(
        bx: u32,
        by: u32,
        bw: u32,
        bh: u32,
        transform: wl_output::Transform,
        y_invert: bool,
    ) -> (u32, u32) {
        let by = if y_invert { bh - 1 - by } else { by };
        let (fx, fy) = match transform {
            wl_output::Transform::Flipped
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped180
            | wl_output::Transform::Flipped270 => (bw - 1 - bx, by),
            _ => (bx, by),
        };
        match transform {
            wl_output::Transform::Normal | wl_output::Transform::Flipped => (fx, fy),
            wl_output::Transform::_90 => (bh - 1 - fy, fx),
            wl_output::Transform::Flipped90 => (fy, bw - 1 - fx),
            wl_output::Transform::_180 | wl_output::Transform::Flipped180 => {
                (bw - 1 - fx, bh - 1 - fy)
            }
            wl_output::Transform::_270 => (fy, bw - 1 - fx),
            wl_output::Transform::Flipped270 => (bh - 1 - fy, fx),
            _ => (fx, fy),
        }
    }

    #[test]
    fn all_eight_transforms_and_y_invert_round_trip() {
        let (bw, bh) = (3u32, 2u32);
        let transforms = [
            wl_output::Transform::Normal,
            wl_output::Transform::_90,
            wl_output::Transform::_180,
            wl_output::Transform::_270,
            wl_output::Transform::Flipped,
            wl_output::Transform::Flipped90,
            wl_output::Transform::Flipped180,
            wl_output::Transform::Flipped270,
        ];
        // Distinct color per buffer pixel `(bx, by)`.
        let color = |bx: u32, by: u32| -> [u8; 3] { [bx as u8 * 40 + 10, by as u8 * 80 + 20, 77] };
        let mut raw = Vec::with_capacity((bw * bh * 4) as usize);
        for by in 0..bh {
            for bx in 0..bw {
                raw.extend_from_slice(&pack_xrgb(color(bx, by)));
            }
        }
        for transform in transforms {
            let (up_w, up_h) = oriented_size(bw, bh, transform);
            for y_invert in [false, true] {
                let mut canvas = vec![0u8; (up_w * up_h * 3) as usize];
                blit_output(
                    &mut canvas,
                    up_w,
                    up_h,
                    Rect::new(0, 0, up_w as i32, up_h as i32),
                    &raw,
                    bw,
                    bh,
                    bw * 4,
                    PixelFormat::Xrgb8888,
                    transform,
                    y_invert,
                );
                for by in 0..bh {
                    for bx in 0..bw {
                        let (ux, uy) = apply_forward(bx, by, bw, bh, transform, y_invert);
                        let i = ((uy * up_w + ux) * 3) as usize;
                        assert_eq!(
                            &canvas[i..i + 3],
                            &color(bx, by),
                            "mismatch for {transform:?} y_invert={y_invert} ({bx},{by}) -> ({ux},{uy})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn composites_mixed_scale_outputs_into_combined_desk() {
        // Left output: logical (0,0) 2x2 at scale 1 (2x2 buffer, red).
        let left_px: Vec<u8> = std::iter::repeat_n(pack_xrgb([255, 0, 0]), 4)
            .flatten()
            .collect();
        // Right output: logical (2,0) 2x2 at scale 2 (4x4 buffer, blue).
        let right_px: Vec<u8> = std::iter::repeat_n(pack_xrgb([0, 0, 255]), 16)
            .flatten()
            .collect();
        let outputs = vec![
            CapturedOutput {
                logical: Rect::new(0, 0, 2, 2),
                scale_hint: 1.0,
                format: PixelFormat::Xrgb8888,
                width: 2,
                height: 2,
                stride: 8,
                transform: wl_output::Transform::Normal,
                y_invert: false,
                pixels: left_px,
            },
            CapturedOutput {
                logical: Rect::new(2, 0, 2, 2),
                scale_hint: 2.0,
                format: PixelFormat::Xrgb8888,
                width: 4,
                height: 4,
                stride: 16,
                transform: wl_output::Transform::Normal,
                y_invert: false,
                pixels: right_px,
            },
        ];
        let (w, h, rgb) = composite(&outputs, &[]).unwrap();
        assert_eq!((w, h), (8, 4));
        assert_eq!(&rgb[0..3], &[255, 0, 0]);
        assert_eq!(&rgb[3 * 3..3 * 3 + 3], &[255, 0, 0]);
        assert_eq!(&rgb[4 * 3..4 * 3 + 3], &[0, 0, 255]);
        assert_eq!(&rgb[7 * 3..7 * 3 + 3], &[0, 0, 255]);
    }

    mod fake_server {
        use super::*;
        use std::collections::{HashMap, VecDeque};
        use std::os::unix::net::UnixStream;

        pub fn push_u32(buf: &mut Vec<u8>, v: u32) {
            buf.extend_from_slice(&v.to_le_bytes());
        }

        pub fn push_i32(buf: &mut Vec<u8>, v: i32) {
            buf.extend_from_slice(&v.to_le_bytes());
        }

        pub fn push_str(buf: &mut Vec<u8>, s: &str) {
            let bytes = s.as_bytes();
            let len = bytes.len() + 1;
            push_u32(buf, len as u32);
            buf.extend_from_slice(bytes);
            buf.push(0);
            let pad = (4 - (len % 4)) % 4;
            buf.extend(std::iter::repeat_n(0u8, pad));
        }

        pub fn read_u32(msg: &[u8], off: &mut usize) -> u32 {
            let v = u32::from_le_bytes(msg[*off..*off + 4].try_into().unwrap());
            *off += 4;
            v
        }

        pub fn read_i32(msg: &[u8], off: &mut usize) -> i32 {
            let v = i32::from_le_bytes(msg[*off..*off + 4].try_into().unwrap());
            *off += 4;
            v
        }

        pub fn read_str(msg: &[u8], off: &mut usize) -> String {
            let len = read_u32(msg, off) as usize;
            let s = std::str::from_utf8(&msg[*off..*off + len - 1])
                .unwrap()
                .to_owned();
            let pad = (4 - (len % 4)) % 4;
            *off += len + pad;
            s
        }

        pub fn send_event(sock: &mut UnixStream, obj: u32, op: u16, payload: &[u8]) {
            let size = 8 + payload.len();
            let mut msg = Vec::with_capacity(size);
            push_u32(&mut msg, obj);
            push_u32(&mut msg, ((size as u32) << 16) | u32::from(op));
            msg.extend_from_slice(payload);
            let _ = sock.write_all(&msg);
        }

        pub fn recv_chunk(
            sock: &UnixStream,
            out: &mut Vec<u8>,
            fds: &mut VecDeque<OwnedFd>,
        ) -> bool {
            let mut data = [0u8; 4096];
            let mut cmsg_buf = [0u8; 128];
            let mut iov = libc::iovec {
                iov_base: data.as_mut_ptr().cast(),
                iov_len: data.len(),
            };
            let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
            hdr.msg_iov = &mut iov;
            hdr.msg_iovlen = 1;
            hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
            hdr.msg_controllen = cmsg_buf.len();
            let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut hdr, 0) };
            if n <= 0 {
                return false;
            }
            out.extend_from_slice(&data[..n as usize]);
            unsafe {
                let mut cmsg = libc::CMSG_FIRSTHDR(&hdr);
                while !cmsg.is_null() {
                    if (*cmsg).cmsg_level == libc::SOL_SOCKET
                        && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                    {
                        let hdr_len = libc::CMSG_LEN(0) as usize;
                        let count =
                            ((*cmsg).cmsg_len - hdr_len) / std::mem::size_of::<libc::c_int>();
                        let ptr = libc::CMSG_DATA(cmsg).cast::<libc::c_int>();
                        for i in 0..count {
                            let fd = ptr.add(i).read_unaligned();
                            fds.push_back(OwnedFd::from_raw_fd(fd));
                        }
                    }
                    cmsg = libc::CMSG_NXTHDR(&hdr, cmsg);
                }
            }
            true
        }

        pub fn write_fd_bytes(fd: &OwnedFd, offset: i64, bytes: &[u8]) {
            let n =
                unsafe { libc::pwrite(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), offset) };
            assert_eq!(n as usize, bytes.len(), "pwrite failed");
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ObjKind {
            Registry,
            Shm,
            Pool,
            Buffer,
            Output,
            ExtSrcMgr,
            ExtSource,
            ExtMgr,
            ExtSession,
            ExtFrame,
            WlrMgr,
            WlrFrame,
        }

        #[derive(Clone, Debug)]
        pub struct PoolInfo {
            pub fd: std::sync::Arc<OwnedFd>,
        }

        #[derive(Clone, Debug)]
        pub struct BufferInfo {
            pub pool_id: u32,
            pub offset: i64,
            pub width: i32,
            pub height: i32,
            pub stride: i32,
            pub format: u32,
        }

        pub struct Server {
            pub globals: Vec<(String, u32)>,
            pub output_mode: (i32, i32),
            pub output_name: String,
            pub ext_behavior: ExtBehavior,
            pub wlr_pixels: Option<Vec<u8>>,
        }

        pub enum ExtBehavior {
            None,
            ConstraintsRetryThenRotate90 { pixels: Vec<u8> },
            NoShmFormat,
        }

        pub struct Report {
            pub frame1_destroyed_before_frame2: bool,
            pub ext_captures: usize,
            pub wlr_captures: usize,
        }

        pub fn spawn(server: Server) -> (Connection, std::thread::JoinHandle<Report>) {
            let (client_sock, mut srv_sock) = UnixStream::pair().unwrap();
            let handle = std::thread::spawn(move || {
                let mut objs: HashMap<u32, ObjKind> = HashMap::new();
                let mut pools: HashMap<u32, PoolInfo> = HashMap::new();
                let mut buffers: HashMap<u32, BufferInfo> = HashMap::new();
                let mut frame_buf: HashMap<u32, u32> = HashMap::new();
                let mut frame_damaged: HashMap<u32, (i32, i32, i32, i32)> = HashMap::new();
                let mut raw = Vec::new();
                let mut fds = VecDeque::new();
                let mut ext_captures = 0usize;
                let mut wlr_captures = 0usize;
                let mut active_ext_frame: Option<u32> = None;
                let mut first_ext_frame: Option<u32> = None;
                let mut frame1_destroyed = false;
                let mut frame1_destroyed_before_frame2 = false;
                let mut current_ext_session: Option<u32> = None;

                let send_delete_id = |sock: &mut UnixStream, id: u32| {
                    let mut p = Vec::new();
                    push_u32(&mut p, id);
                    send_event(sock, 1, 1, &p);
                };

                loop {
                    while raw.len() >= 8 {
                        let obj = u32::from_le_bytes(raw[0..4].try_into().unwrap());
                        let size_op = u32::from_le_bytes(raw[4..8].try_into().unwrap());
                        let size = (size_op >> 16) as usize;
                        let op = (size_op & 0xffff) as u16;
                        if raw.len() < size {
                            break;
                        }
                        let msg: Vec<u8> = raw.drain(..size).collect();
                        let body = &msg[8..];
                        let mut off = 0usize;

                        if obj == 1 {
                            match op {
                                0 => {
                                    // wl_display.sync
                                    let cb = read_u32(body, &mut off);
                                    let mut p = Vec::new();
                                    push_u32(&mut p, 0);
                                    send_event(&mut srv_sock, cb, 0, &p);
                                    send_delete_id(&mut srv_sock, cb);
                                }
                                1 => {
                                    // wl_display.get_registry
                                    let reg = read_u32(body, &mut off);
                                    objs.insert(reg, ObjKind::Registry);
                                    for (i, (iface, ver)) in server.globals.iter().enumerate() {
                                        let mut p = Vec::new();
                                        push_u32(&mut p, (i + 1) as u32);
                                        push_str(&mut p, iface);
                                        push_u32(&mut p, *ver);
                                        send_event(&mut srv_sock, reg, 0, &p);
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }

                        let Some(&kind) = objs.get(&obj) else {
                            continue;
                        };
                        match (kind, op) {
                            (ObjKind::Registry, 0) => {
                                let _name = read_u32(body, &mut off);
                                let iface = read_str(body, &mut off);
                                let _ver = read_u32(body, &mut off);
                                let id = read_u32(body, &mut off);
                                match iface.as_str() {
                                    "wl_shm" => {
                                        objs.insert(id, ObjKind::Shm);
                                    }
                                    "wl_output" => {
                                        objs.insert(id, ObjKind::Output);
                                        let mut geom = Vec::new();
                                        push_i32(&mut geom, 0);
                                        push_i32(&mut geom, 0);
                                        push_i32(&mut geom, 0);
                                        push_i32(&mut geom, 0);
                                        push_i32(&mut geom, 0);
                                        push_str(&mut geom, "Test");
                                        push_str(&mut geom, "Fake");
                                        push_i32(&mut geom, wl_output::Transform::Normal as i32);
                                        send_event(&mut srv_sock, id, 0, &geom);

                                        let mut mode = Vec::new();
                                        push_u32(&mut mode, 1);
                                        push_i32(&mut mode, server.output_mode.0);
                                        push_i32(&mut mode, server.output_mode.1);
                                        push_i32(&mut mode, 60_000);
                                        send_event(&mut srv_sock, id, 1, &mode);

                                        let mut scale = Vec::new();
                                        push_i32(&mut scale, 1);
                                        send_event(&mut srv_sock, id, 3, &scale);

                                        let mut name = Vec::new();
                                        push_str(&mut name, &server.output_name);
                                        send_event(&mut srv_sock, id, 4, &name);

                                        send_event(&mut srv_sock, id, 2, &[]);
                                    }
                                    "ext_output_image_capture_source_manager_v1" => {
                                        objs.insert(id, ObjKind::ExtSrcMgr);
                                    }
                                    "ext_image_copy_capture_manager_v1" => {
                                        objs.insert(id, ObjKind::ExtMgr);
                                    }
                                    "zwlr_screencopy_manager_v1" => {
                                        objs.insert(id, ObjKind::WlrMgr);
                                    }
                                    _ => {}
                                }
                            }
                            (ObjKind::Shm, 0) => {
                                // create_pool(id, fd, size)
                                let id = read_u32(body, &mut off);
                                let _size = read_i32(body, &mut off);
                                let fd = fds.pop_front().expect("missing shm fd");
                                objs.insert(id, ObjKind::Pool);
                                pools.insert(
                                    id,
                                    PoolInfo {
                                        fd: std::sync::Arc::new(fd),
                                    },
                                );
                            }
                            (ObjKind::Pool, 0) => {
                                // create_buffer(id, offset, w, h, stride, format)
                                let id = read_u32(body, &mut off);
                                let offset = read_i32(body, &mut off) as i64;
                                let width = read_i32(body, &mut off);
                                let height = read_i32(body, &mut off);
                                let stride = read_i32(body, &mut off);
                                let format = read_u32(body, &mut off);
                                objs.insert(id, ObjKind::Buffer);
                                buffers.insert(
                                    id,
                                    BufferInfo {
                                        pool_id: obj,
                                        offset,
                                        width,
                                        height,
                                        stride,
                                        format,
                                    },
                                );
                            }
                            (ObjKind::Pool, 1) => {
                                pools.remove(&obj);
                                objs.remove(&obj);
                                send_delete_id(&mut srv_sock, obj);
                            }
                            (ObjKind::Buffer, 0) => {
                                buffers.remove(&obj);
                                objs.remove(&obj);
                                send_delete_id(&mut srv_sock, obj);
                            }
                            (ObjKind::Output, 0)
                            | (ObjKind::ExtSrcMgr, 1)
                            | (ObjKind::ExtSource, 0)
                            | (ObjKind::ExtMgr, 2)
                            | (ObjKind::ExtSession, 1)
                            | (ObjKind::WlrMgr, 2)
                            | (ObjKind::WlrFrame, 1) => {
                                objs.remove(&obj);
                                send_delete_id(&mut srv_sock, obj);
                            }
                            (ObjKind::ExtSrcMgr, 0) => {
                                // create_source(source, output)
                                let id = read_u32(body, &mut off);
                                objs.insert(id, ObjKind::ExtSource);
                            }
                            (ObjKind::ExtMgr, 0) => {
                                // create_session(session, source, options)
                                let id = read_u32(body, &mut off);
                                objs.insert(id, ObjKind::ExtSession);
                                current_ext_session = Some(id);
                                match &server.ext_behavior {
                                    ExtBehavior::None => {}
                                    ExtBehavior::ConstraintsRetryThenRotate90 { .. } => {
                                        let mut sz = Vec::new();
                                        push_u32(&mut sz, 1);
                                        push_u32(&mut sz, 1);
                                        send_event(&mut srv_sock, id, 0, &sz);

                                        let mut fmt = Vec::new();
                                        push_u32(&mut fmt, wl_shm::Format::Xrgb8888 as u32);
                                        send_event(&mut srv_sock, id, 1, &fmt);

                                        send_event(&mut srv_sock, id, 4, &[]);
                                    }
                                    ExtBehavior::NoShmFormat => {
                                        let mut sz = Vec::new();
                                        push_u32(&mut sz, 2);
                                        push_u32(&mut sz, 2);
                                        send_event(&mut srv_sock, id, 0, &sz);
                                        send_event(&mut srv_sock, id, 4, &[]);
                                    }
                                }
                            }
                            (ObjKind::ExtSession, 0) => {
                                // create_frame(frame)
                                let id = read_u32(body, &mut off);
                                assert!(
                                    active_ext_frame.is_none(),
                                    "duplicate_frame: previous ext frame was not destroyed"
                                );
                                if first_ext_frame.is_none() {
                                    first_ext_frame = Some(id);
                                } else if frame1_destroyed {
                                    frame1_destroyed_before_frame2 = true;
                                }
                                active_ext_frame = Some(id);
                                objs.insert(id, ObjKind::ExtFrame);
                            }
                            (ObjKind::ExtFrame, 0) => {
                                // destroy
                                if first_ext_frame == Some(obj) {
                                    frame1_destroyed = true;
                                }
                                if active_ext_frame == Some(obj) {
                                    active_ext_frame = None;
                                }
                                frame_buf.remove(&obj);
                                frame_damaged.remove(&obj);
                                objs.remove(&obj);
                                send_delete_id(&mut srv_sock, obj);
                            }
                            (ObjKind::ExtFrame, 1) => {
                                // attach_buffer(buffer)
                                let buf = read_u32(body, &mut off);
                                frame_buf.insert(obj, buf);
                            }
                            (ObjKind::ExtFrame, 2) => {
                                // damage_buffer(x, y, w, h)
                                let x = read_i32(body, &mut off);
                                let y = read_i32(body, &mut off);
                                let w = read_i32(body, &mut off);
                                let h = read_i32(body, &mut off);
                                frame_damaged.insert(obj, (x, y, w, h));
                            }
                            (ObjKind::ExtFrame, 3) => {
                                // capture
                                ext_captures += 1;
                                let buf_id = frame_buf[&obj];
                                let buf = &buffers[&buf_id];
                                let dmg = frame_damaged[&obj];
                                assert_eq!(buf.format, wl_shm::Format::Xrgb8888 as u32);
                                assert_eq!(dmg, (0, 0, buf.width, buf.height));
                                if let ExtBehavior::ConstraintsRetryThenRotate90 { pixels } =
                                    &server.ext_behavior
                                {
                                    if ext_captures == 1 {
                                        assert_eq!((buf.width, buf.height), (1, 1));
                                        let mut fail = Vec::new();
                                        push_u32(
                                            &mut fail,
                                            ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints as u32,
                                        );
                                        send_event(&mut srv_sock, obj, 4, &fail);

                                        let sess = current_ext_session.unwrap();
                                        let mut sz = Vec::new();
                                        push_u32(&mut sz, 3);
                                        push_u32(&mut sz, 2);
                                        send_event(&mut srv_sock, sess, 0, &sz);

                                        let mut fmt = Vec::new();
                                        push_u32(&mut fmt, wl_shm::Format::Xrgb8888 as u32);
                                        send_event(&mut srv_sock, sess, 1, &fmt);

                                        send_event(&mut srv_sock, sess, 4, &[]);
                                    } else {
                                        assert_eq!((buf.width, buf.height, buf.stride), (3, 2, 12));
                                        let pool = &pools[&buf.pool_id];
                                        write_fd_bytes(&pool.fd, buf.offset, pixels);
                                        let mut tr = Vec::new();
                                        push_u32(&mut tr, wl_output::Transform::_90 as u32);
                                        send_event(&mut srv_sock, obj, 0, &tr);
                                        send_event(&mut srv_sock, obj, 3, &[]);
                                    }
                                }
                            }
                            (ObjKind::WlrMgr, 0) => {
                                // capture_output(frame, overlay_cursor, output)
                                let id = read_u32(body, &mut off);
                                objs.insert(id, ObjKind::WlrFrame);
                                let mut b = Vec::new();
                                push_u32(&mut b, wl_shm::Format::Xrgb8888 as u32);
                                push_u32(&mut b, server.output_mode.0 as u32);
                                push_u32(&mut b, server.output_mode.1 as u32);
                                push_u32(&mut b, (server.output_mode.0 * 4) as u32);
                                send_event(&mut srv_sock, id, 0, &b);
                                send_event(&mut srv_sock, id, 6, &[]);
                            }
                            (ObjKind::WlrFrame, 0) => {
                                // copy(buffer)
                                wlr_captures += 1;
                                let buf_id = read_u32(body, &mut off);
                                let buf = &buffers[&buf_id];
                                let pool = &pools[&buf.pool_id];
                                let px = server.wlr_pixels.as_ref().unwrap();
                                write_fd_bytes(&pool.fd, buf.offset, px);
                                let mut ready = Vec::new();
                                push_u32(&mut ready, 0);
                                push_u32(&mut ready, 0);
                                push_u32(&mut ready, 0);
                                send_event(&mut srv_sock, obj, 2, &ready);
                            }
                            _ => {}
                        }
                    }
                    if !recv_chunk(&srv_sock, &mut raw, &mut fds) {
                        break;
                    }
                }
                Report {
                    frame1_destroyed_before_frame2,
                    ext_captures,
                    wlr_captures,
                }
            });
            let conn = Connection::from_socket(client_sock).unwrap();
            (conn, handle)
        }

        pub fn parse_ppm(path: &Path) -> (u32, u32, Vec<u8>) {
            let bytes = std::fs::read(path).unwrap();
            let mut newlines = 0;
            let mut header_end = 0;
            for (i, b) in bytes.iter().enumerate() {
                if *b == b'\n' {
                    newlines += 1;
                    if newlines == 3 {
                        header_end = i + 1;
                        break;
                    }
                }
            }
            let header = std::str::from_utf8(&bytes[..header_end]).unwrap();
            let mut parts = header.split_whitespace();
            assert_eq!(parts.next(), Some("P6"));
            let w: u32 = parts.next().unwrap().parse().unwrap();
            let h: u32 = parts.next().unwrap().parse().unwrap();
            assert_eq!(parts.next(), Some("255"));
            (w, h, bytes[header_end..].to_vec())
        }
    }

    #[test]
    fn protocol_detection_prefers_ext_and_requires_output_source_manager() {
        let cases = [
            (
                vec![
                    ("wl_shm".into(), 1),
                    ("ext_image_copy_capture_manager_v1".into(), 1),
                    ("ext_output_image_capture_source_manager_v1".into(), 1),
                    ("zwlr_screencopy_manager_v1".into(), 3),
                ],
                Some("ext-image-copy-capture-v1"),
            ),
            (
                vec![
                    ("wl_shm".into(), 1),
                    ("ext_image_copy_capture_manager_v1".into(), 1),
                    ("zwlr_screencopy_manager_v1".into(), 3),
                ],
                Some("zwlr-screencopy-v1"),
            ),
            (
                vec![
                    ("ext_image_copy_capture_manager_v1".into(), 1),
                    ("ext_output_image_capture_source_manager_v1".into(), 1),
                ],
                None,
            ),
        ];
        for (globals, expected) in cases {
            let (conn, handle) = fake_server::spawn(fake_server::Server {
                globals,
                output_mode: (2, 2),
                output_name: "TEST-1".into(),
                ext_behavior: fake_server::ExtBehavior::None,
                wlr_pixels: None,
            });
            assert_eq!(protocol_on(&conn), expected);
            drop(conn);
            let _ = handle.join().unwrap();
        }
    }

    #[test]
    fn ext_capture_handles_transform_and_constraints_retry() {
        let (bw, bh) = (3u32, 2u32);
        let color = |bx: u32, by: u32| -> [u8; 3] { [bx as u8 * 40 + 10, by as u8 * 80 + 20, 77] };
        let mut raw = Vec::with_capacity((bw * bh * 4) as usize);
        for by in 0..bh {
            for bx in 0..bw {
                raw.extend_from_slice(&pack_xrgb(color(bx, by)));
            }
        }
        let (conn, handle) = fake_server::spawn(fake_server::Server {
            globals: vec![
                ("wl_shm".into(), 1),
                ("wl_output".into(), 4),
                ("ext_image_copy_capture_manager_v1".into(), 1),
                ("ext_output_image_capture_source_manager_v1".into(), 1),
            ],
            output_mode: (bw as i32, bh as i32),
            output_name: "TEST-1".into(),
            ext_behavior: fake_server::ExtBehavior::ConstraintsRetryThenRotate90 { pixels: raw },
            wlr_pixels: None,
        });
        let out = std::env::temp_dir().join(format!("lineside-ext-rot-{}.ppm", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let monitors = vec![geom::Monitor {
            name: "TEST-1".into(),
            rect: Rect::new(0, 0, bh as i32, bw as i32),
            scale: 1.0,
            focused: true,
            workspaces: vec![1],
            workspace_name: "1".into(),
        }];
        let ok = try_grab_on(&conn, &out, &monitors).unwrap();
        assert!(ok);
        drop(conn);
        let report = handle.join().unwrap();
        assert_eq!(report.ext_captures, 2);
        assert!(report.frame1_destroyed_before_frame2);

        let (w, h, rgb) = fake_server::parse_ppm(&out);
        let _ = std::fs::remove_file(&out);
        assert_eq!((w, h), (bh, bw));
        for by in 0..bh {
            for bx in 0..bw {
                let (ux, uy) = apply_forward(bx, by, bw, bh, wl_output::Transform::_90, false);
                let i = ((uy * w + ux) * 3) as usize;
                assert_eq!(&rgb[i..i + 3], &color(bx, by));
            }
        }
    }

    #[test]
    fn ext_failure_falls_back_to_zwlr_screencopy() {
        let px_colors = [[10u8, 20, 30], [40, 50, 60], [70, 80, 90], [100, 110, 120]];
        let wlr_pixels: Vec<u8> = px_colors.iter().flat_map(|c| pack_xrgb(*c)).collect();
        let (conn, handle) = fake_server::spawn(fake_server::Server {
            globals: vec![
                ("wl_shm".into(), 1),
                ("wl_output".into(), 4),
                ("ext_image_copy_capture_manager_v1".into(), 1),
                ("ext_output_image_capture_source_manager_v1".into(), 1),
                ("zwlr_screencopy_manager_v1".into(), 3),
            ],
            output_mode: (2, 2),
            output_name: "TEST-1".into(),
            ext_behavior: fake_server::ExtBehavior::NoShmFormat,
            wlr_pixels: Some(wlr_pixels),
        });
        let out = std::env::temp_dir().join(format!("lineside-ext-fb-{}.ppm", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let ok = try_grab_on(&conn, &out, &[]).unwrap();
        assert!(ok);
        drop(conn);
        let report = handle.join().unwrap();
        assert_eq!(report.wlr_captures, 1);

        let (w, h, rgb) = fake_server::parse_ppm(&out);
        let _ = std::fs::remove_file(&out);
        assert_eq!((w, h), (2, 2));
        for (idx, expected) in px_colors.iter().enumerate() {
            assert_eq!(&rgb[idx * 3..idx * 3 + 3], expected);
        }
    }
}
