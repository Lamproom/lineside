//! Native Wayland screen capture through `zwlr-screencopy-v1`.
//!
//! Grabs every advertised `wl_output` into an anonymous shared-memory buffer,
//! applies `Y_INVERT` and all eight `wl_output::Transform` orientations,
//! composites all outputs into the combined logical bounding box at the
//! highest output scale (matching `grim -t ppm`), and writes a binary PPM
//! atomically.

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

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    outputs: Vec<OutputInfo>,
    xdg_outputs: Vec<zxdg_output_v1::ZxdgOutputV1>,
    frame: FrameState,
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

/// Returns `true` if the Wayland compositor advertises `zwlr_screencopy_manager_v1`
/// and `wl_shm`.
pub fn available() -> bool {
    let Ok(conn) = Connection::connect_to_env() else {
        return false;
    };
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    if roundtrip_deadline(
        &conn,
        &mut queue,
        &mut state,
        &qh,
        Instant::now() + Duration::from_secs(2),
    )
    .is_err()
    {
        return false;
    }
    let has_screencopy = state
        .globals
        .iter()
        .any(|(_, i, _)| i == "zwlr_screencopy_manager_v1");
    let has_shm = state.globals.iter().any(|(_, i, _)| i == "wl_shm");
    has_screencopy && has_shm
}

/// Captures the whole desk via `zwlr-screencopy-v1`, returning `Ok(false)` when
/// Wayland or the screencopy protocol is unavailable (so `auto` mode can fall
/// back to `grim`).
pub fn try_grab(out: &Path, monitors: &[geom::Monitor]) -> Result<bool> {
    let Ok(conn) = Connection::connect_to_env() else {
        return Ok(false);
    };
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    roundtrip_deadline(&conn, &mut queue, &mut state, &qh, deadline)
        .context("reading Wayland globals")?;

    let shm_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "wl_shm")
        .map(|(n, _, v)| (*n, (*v).min(1)));
    let mgr_g = state
        .globals
        .iter()
        .find(|(_, i, _)| i == "zwlr_screencopy_manager_v1")
        .map(|(n, _, v)| (*n, (*v).min(3)));
    let (Some((shm_name, shm_ver)), Some((mgr_name, mgr_ver))) = (shm_g, mgr_g) else {
        return Ok(false);
    };
    let shm: wl_shm::WlShm = registry.bind(shm_name, shm_ver, &qh, ());
    let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 =
        registry.bind(mgr_name, mgr_ver, &qh, ());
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
    roundtrip_deadline(&conn, &mut queue, &mut state, &qh, deadline)
        .context("reading wl_output metadata")?;

    if let Some(mgr) = &xdg_mgr {
        for (idx, o) in state.outputs.iter().enumerate() {
            let xdg = mgr.get_xdg_output(&o.proxy, &qh, idx);
            state.xdg_outputs.push(xdg);
        }
        roundtrip_deadline(&conn, &mut queue, &mut state, &qh, deadline)
            .context("reading xdg_output metadata")?;
    }

    let mut captured = Vec::with_capacity(state.outputs.len());
    for idx in 0..state.outputs.len() {
        let logical = match state.outputs[idx].logical_rect(monitors) {
            Some(r) if !r.is_empty() => r,
            _ => continue,
        };
        let transform = state.outputs[idx].transform;
        let scale_hint = state.outputs[idx]
            .resolved_name()
            .and_then(|name| monitors.iter().find(|m| m.name == name))
            .map(|m| m.scale)
            .filter(|s| *s > 0.0)
            .unwrap_or(state.outputs[idx].wl_scale.max(1) as f64);

        state.frame = FrameState::default();
        let frame = manager.capture_output(0, &state.outputs[idx].proxy, &qh, ());
        let need_buffer_done = manager.version() >= 3;
        if let Err(e) = dispatch_until(&conn, &mut queue, &mut state, deadline, |s| {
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
        let offer = state
            .frame
            .offers
            .iter()
            .copied()
            .next()
            .ok_or_else(|| anyhow!("compositor offered no supported wl_shm format"))?;
        let min_stride = (offer.width as usize)
            .checked_mul(offer.format.bytes_per_pixel())
            .ok_or_else(|| anyhow!("screencopy width overflow"))?;
        if offer.width == 0 || offer.height == 0 || (offer.stride as usize) < min_stride {
            frame.destroy();
            bail!(
                "invalid screencopy buffer geometry {}x{} stride {}",
                offer.width,
                offer.height,
                offer.stride
            );
        }
        let byte_len = (offer.stride as usize)
            .checked_mul(offer.height as usize)
            .ok_or_else(|| anyhow!("screencopy buffer size overflow"))?;
        let pool_size = i32::try_from(byte_len).context("screencopy pool exceeds i32")?;

        let (fd, mapping) = MmapGuard::create(byte_len)?;
        let pool = shm.create_pool(fd.as_fd(), pool_size, &qh, ());
        let buffer = pool.create_buffer(
            0,
            offer.width as i32,
            offer.height as i32,
            offer.stride as i32,
            offer.format.to_wl_shm(),
            &qh,
            (),
        );
        frame.copy(&buffer);
        let copy_res = dispatch_until(&conn, &mut queue, &mut state, deadline, |s| {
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

    for xdg in state.xdg_outputs.drain(..) {
        xdg.destroy();
    }
    for o in state.outputs.drain(..) {
        o.proxy.release();
    }
    if let Some(mgr) = xdg_mgr {
        mgr.destroy();
    }
    manager.destroy();
    let _ = conn.flush();

    if captured.is_empty() {
        bail!("no outputs captured via zwlr-screencopy-v1");
    }
    let (canvas_w, canvas_h, canvas) = composite(&captured, monitors)?;
    write_ppm_atomic(out, canvas_w, canvas_h, &canvas)?;
    Ok(true)
}

/// Captures the whole desk via `zwlr-screencopy-v1`, failing when unavailable.
pub fn grab(out: &Path, monitors: &[geom::Monitor]) -> Result<()> {
    if !try_grab(out, monitors)? {
        bail!("zwlr-screencopy-v1 is not available on this Wayland session");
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
}
