//! The desktop's real cursor image (arrow, text beam, hand, resize arrows...) through an
//! ext-image-copy-capture-v1 pointer cursor session, for compositors that offer one
//! (Hyprland). A thread keeps capturing: the compositor answers a capture only when the
//! cursor changes, so this costs nothing while it stays the same.
//!
//! Hyprland 0.57 draws only cursors that a program supplies as a surface; for the named
//! cursors it draws itself (cursor-shape-v1, what most programs use now) the copy is fully
//! transparent. Such images are dropped, so the viewer keeps the previous one.

use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use tracing::{debug, warn};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_output::{self, WlOutput},
    wl_pointer::WlPointer,
    wl_registry,
    wl_seat::WlSeat,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_cursor_session_v1::{
        self as cursor_ev, ExtImageCopyCaptureCursorSessionV1,
    },
    ext_image_copy_capture_frame_v1::{self as frame_ev, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_image_copy_capture_session_v1::{self as session_ev, ExtImageCopyCaptureSessionV1},
};

use super::{CursorCell, unpremultiply};
use crate::source::CursorImage;

/// How long setup may take before the theme cursor is used instead.
const SETUP_TIMEOUT: Duration = Duration::from_secs(3);
/// How often the capture thread looks at its stop flag.
const POLL: Duration = Duration::from_millis(200);
/// Stops the capture thread when dropped.
pub struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Starts capturing `output`'s cursor into `cell`. Fails when the compositor has no cursor
/// sessions or no such output.
pub fn start(output: &str, cell: Arc<CursorCell>) -> Result<Guard> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (thread_stop, output) = (stop.clone(), output.to_string());
    std::thread::Builder::new()
        .name("ennyn-cursor".into())
        .spawn(move || {
            let mut capture = match Capture::connect(&output) {
                Ok(c) => c,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            if let Err(e) = capture.run(&thread_stop, &cell) {
                warn!("cursor shape capture stopped: {e:#}");
            }
        })
        .context("starting the cursor thread")?;
    match ready_rx.recv_timeout(SETUP_TIMEOUT) {
        Ok(Ok(())) => Ok(Guard(stop)),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            bail!("the compositor did not set up a cursor session in time")
        }
    }
}

struct Capture {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    _source: ExtImageCaptureSourceV1,
    _cursor: ExtImageCopyCaptureCursorSessionV1,
    session: ExtImageCopyCaptureSessionV1,
    shm: WlShm,
}

#[derive(Default)]
struct State {
    outputs: Vec<(WlOutput, Option<String>)>,
    /// Buffer size from the session, in effect once `done` arrived.
    pending_size: (u32, u32),
    size: Option<(u32, u32)>,
    argb: bool,
    stopped: bool,
    hotspot: (i32, i32),
    on_output: bool,
    result: Option<std::result::Result<(), String>>,
}

struct Buffer {
    fd: OwnedFd,
    buffer: WlBuffer,
    size: (u32, u32),
}

impl Capture {
    fn connect(output: &str) -> Result<Self> {
        let conn = Connection::connect_to_env().context("connecting to Wayland")?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let mut state = State {
            outputs: globals.contents().with_list(|list| {
                list.iter()
                    .filter(|g| g.interface == "wl_output" && g.version >= 4)
                    .map(|g| {
                        let o = globals
                            .registry()
                            .bind::<WlOutput, _, _>(g.name, 4, &qh, ());
                        (o, None)
                    })
                    .collect()
            }),
            ..State::default()
        };
        let src_mgr: ExtOutputImageCaptureSourceManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .context("no ext_output_image_capture_source_manager_v1")?;
        let mgr: ExtImageCopyCaptureManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .context("no ext_image_copy_capture_manager_v1")?;
        let seat: WlSeat = globals.bind(&qh, 1..=9, ()).context("no wl_seat")?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).context("no wl_shm")?;
        queue.roundtrip(&mut state)?;
        let wl_out = state
            .outputs
            .iter()
            .find(|(_, n)| n.as_deref() == Some(output))
            .map(|(o, _)| o.clone())
            .ok_or_else(|| anyhow!("no Wayland output named {output}"))?;
        let pointer = seat.get_pointer(&qh, ());
        let source = src_mgr.create_source(&wl_out, &qh, ());
        let cursor = mgr.create_pointer_cursor_session(&source, &pointer, &qh, ());
        let session = cursor.get_capture_session(&qh, ());
        queue.roundtrip(&mut state)?;
        if state.stopped {
            bail!("the compositor stopped the cursor session at once");
        }
        Ok(Self {
            conn,
            queue,
            state,
            _source: source,
            _cursor: cursor,
            session,
            shm,
        })
    }

    fn run(&mut self, stop: &AtomicBool, cell: &CursorCell) -> Result<()> {
        let qh = self.queue.handle();
        let shm = self.shm.clone();
        let mut buffer: Option<Buffer> = None;
        let mut frame: Option<ExtImageCopyCaptureFrameV1> = None;
        let mut told_empty = false;
        while !stop.load(Ordering::Relaxed) {
            if self.state.stopped {
                bail!("the compositor ended the cursor session");
            }
            if frame.is_none()
                && let Some(size) = self.state.size
            {
                if !self.state.argb {
                    bail!("the compositor offers no ARGB8888 buffers for the cursor");
                }
                if buffer.as_ref().map(|b| b.size) != Some(size) {
                    if let Some(old) = buffer.take() {
                        old.buffer.destroy();
                    }
                    buffer = Some(Buffer::new(&shm, size, &qh)?);
                }
                let b = buffer.as_ref().expect("allocated above");
                let f = self.session.create_frame(&qh, ());
                f.attach_buffer(&b.buffer);
                f.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
                f.capture();
                frame = Some(f);
            }
            self.dispatch(POLL)?;
            let Some(result) = self.state.result.take() else {
                continue;
            };
            if let Some(f) = frame.take() {
                f.destroy();
            }
            match result {
                Ok(()) => {
                    let b = buffer.as_ref().expect("a frame had a buffer");
                    if !self.state.on_output {
                        continue;
                    }
                    let img = read_image(b, self.state.hotspot)?;
                    if img.pixels.iter().any(|p| p >> 24 != 0) {
                        cell.publish(img);
                    } else if !told_empty {
                        debug!("the compositor sent an empty cursor image; keeping the last one");
                        told_empty = true;
                    }
                }
                Err(reason) => {
                    debug!(%reason, "cursor frame failed");
                    if reason == "buffer_constraints" {
                        // New constraints follow with `done`; wait for them.
                        self.state.size = None;
                    } else if reason == "stopped" {
                        bail!("the compositor stopped the cursor session");
                    } else {
                        std::thread::sleep(POLL);
                    }
                }
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, timeout: Duration) -> Result<()> {
        if self.queue.dispatch_pending(&mut self.state)? > 0 {
            return Ok(());
        }
        self.conn.flush()?;
        let Some(guard) = self.queue.prepare_read() else {
            self.queue.dispatch_pending(&mut self.state)?;
            return Ok(());
        };
        let deadline = Instant::now() + timeout;
        let mut pfd = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128) as i32;
        // SAFETY: `pfd` is a valid pollfd and the count is 1.
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n <= 0 {
            return Ok(());
        }
        match guard.read() {
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        self.queue.dispatch_pending(&mut self.state)?;
        Ok(())
    }
}

impl Buffer {
    fn new(shm: &WlShm, size: (u32, u32), qh: &QueueHandle<State>) -> Result<Self> {
        anyhow::ensure!(
            size.0 > 0 && size.1 > 0 && size.0 <= 1024 && size.1 <= 1024,
            "unexpected cursor buffer size {size:?}"
        );
        let len = size.0 as i32 * size.1 as i32 * 4;
        // SAFETY: memfd_create with a static name; the fd is owned right after.
        let fd = unsafe {
            let fd = libc::memfd_create(c"ennyn-cursor".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error()).context("memfd_create");
            }
            OwnedFd::from_raw_fd(fd)
        };
        std::fs::File::from(fd.try_clone()?).set_len(len as u64)?;
        let pool: WlShmPool = shm.create_pool(fd.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(
            0,
            size.0 as i32,
            size.1 as i32,
            size.0 as i32 * 4,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        pool.destroy();
        Ok(Self { fd, buffer, size })
    }
}

fn read_image(b: &Buffer, hotspot: (i32, i32)) -> Result<CursorImage> {
    let (w, h) = b.size;
    let mut bytes = vec![0u8; (w * h * 4) as usize];
    std::fs::File::from(b.fd.try_clone()?).read_exact_at(&mut bytes, 0)?;
    let pixels = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| unpremultiply(u32::from_le_bytes(*p)))
        .collect();
    let clamp = |v: i32, max: u32| v.clamp(0, max.saturating_sub(1) as i32) as u16;
    Ok(CursorImage {
        serial: 0,
        width: w as u16,
        height: h as u16,
        hotspot: (clamp(hotspot.0, w), clamp(hotspot.1, h)),
        pixels,
    })
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.iter_mut().find(|(o, _)| o == output)
        {
            entry.1 = Some(name);
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: cursor_ev::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            cursor_ev::Event::Enter => state.on_output = true,
            cursor_ev::Event::Leave => state.on_output = false,
            cursor_ev::Event::Hotspot { x, y } => state.hotspot = (x, y),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: session_ev::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            session_ev::Event::BufferSize { width, height } => state.pending_size = (width, height),
            session_ev::Event::ShmFormat {
                format: WEnum::Value(wl_shm::Format::Argb8888),
            } => state.argb = true,
            session_ev::Event::Done => state.size = Some(state.pending_size),
            session_ev::Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: frame_ev::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame_ev::Event::Ready => state.result = Some(Ok(())),
            frame_ev::Event::Failed { reason } => {
                let reason = match reason {
                    WEnum::Value(frame_ev::FailureReason::BufferConstraints) => {
                        "buffer_constraints"
                    }
                    WEnum::Value(frame_ev::FailureReason::Stopped) => "stopped",
                    _ => "unknown",
                };
                state.result = Some(Err(reason.into()));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlPointer,
        _: <WlPointer as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: <WlBuffer as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints the cursor images `ENNYN_LIVE_OUTPUT` reports for a few seconds; move the
    /// mouse over text and links meanwhile. Capture only; sends no input.
    #[test]
    #[ignore = "needs a compositor with cursor sessions"]
    fn live_cursor_shapes() {
        let output = std::env::var("ENNYN_LIVE_OUTPUT").expect("ENNYN_LIVE_OUTPUT");
        let cell = Arc::new(CursorCell::default());
        let _guard = start(&output, cell.clone()).unwrap();
        let mut seen = 0;
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            if let Some(img) = cell.newer_than(seen) {
                seen = img.serial;
                println!(
                    "{}x{} hotspot {:?}, {} opaque pixels",
                    img.width,
                    img.height,
                    img.hotspot,
                    img.pixels.iter().filter(|p| *p >> 24 != 0).count()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
