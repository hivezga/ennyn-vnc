//! Frames from a PipeWire screen-cast stream, as GNOME and KDE hand them out.
//!
//! The PipeWire loop runs on a thread of its own and keeps only the newest frame; `advance`
//! converts it on the caller's thread, finding the changed rows the same way the Hyprland
//! capture does. Only shared-memory buffers in BGRx or BGRA are asked for, which both
//! compositors offer when the consumer lists no DMA-BUF modifiers.
//!
//! The cursor is not drawn into the picture: the compositor sends its image as buffer
//! metadata (`SPA_META_Cursor`) when it changes, and it goes to a [`CursorCell`].

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use tracing::{debug, info, warn};

use super::{CursorCell, unpremultiply};
use crate::encode::Rect;
use crate::source::{CursorImage, Frame, FrameSource};

/// How long `new` waits for the compositor's first frame.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// How long `advance` waits for a new frame before reporting no change.
const POLL: Duration = Duration::from_millis(5);
/// Largest cursor bitmap accepted, in pixels a side.
const CURSOR_MAX: u32 = 1024;

/// `CURSOR_META_SIZE(w, h)` from PipeWire's examples: the cursor and bitmap headers plus
/// the pixels.
const fn cursor_meta_size(w: u32, h: u32) -> i32 {
    (std::mem::size_of::<spa::sys::spa_meta_cursor>()
        + std::mem::size_of::<spa::sys::spa_meta_bitmap>()
        + (w * h * 4) as usize) as i32
}

#[derive(Default)]
struct Latest {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
    /// Bumped for every frame copied in.
    seq: u64,
    /// The stream failed or the compositor closed it.
    ended: Option<String>,
}

struct Shared {
    latest: Mutex<Latest>,
    ready: Condvar,
}

/// Whatever keeps the compositor's stream alive (a D-Bus session, a Wayland stream object).
/// It is dropped after the PipeWire stream, and may know the compositor ended it before
/// PipeWire says so.
pub trait Keep: Send {
    fn ended(&self) -> Option<String> {
        None
    }
}

/// A frame source fed by PipeWire node `node`, kept alive by `keep`.
pub struct PwFrames {
    shared: Arc<Shared>,
    frame: Frame,
    dirty: Vec<Rect>,
    seen: u64,
    ended: Option<String>,
    quit: Option<pw::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    keep: Box<dyn Keep>,
}

impl PwFrames {
    /// Blocks until the first frame arrives so `size` is known.
    /// `size`, when given, is the only size offered: a virtual monitor takes its size from it.
    pub fn new(
        node: u32,
        keep: Box<dyn Keep>,
        cursor: Arc<CursorCell>,
        size: Option<(u32, u32)>,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            latest: Mutex::new(Latest::default()),
            ready: Condvar::new(),
        });
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<Result<()>>();
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || {
                if let Err(e) = run(
                    node,
                    size,
                    thread_shared.clone(),
                    cursor,
                    quit_rx,
                    &started_tx,
                ) {
                    let _ = started_tx.send(Err(anyhow!("{e:#}")));
                    let mut l = thread_shared.latest.lock().unwrap();
                    l.ended = Some(format!("{e:#}"));
                    thread_shared.ready.notify_all();
                }
            })
            .context("starting the PipeWire thread")?;
        let mut me = Self {
            shared,
            frame: Frame {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            },
            dirty: Vec::new(),
            seen: 0,
            ended: None,
            quit: Some(quit),
            thread: Some(thread),
            keep,
        };
        started_rx
            .recv_timeout(FIRST_FRAME)
            .map_err(|_| anyhow!("PipeWire did not start"))??;
        let deadline = std::time::Instant::now() + FIRST_FRAME;
        while !me.take(Duration::from_millis(100))? {
            if let Some(why) = me.keep.ended() {
                bail!("{why}");
            }
            if std::time::Instant::now() >= deadline {
                bail!("no frame from PipeWire node {node} within {FIRST_FRAME:?}");
            }
        }
        info!(node, size = ?(me.frame.width, me.frame.height), "PipeWire stream running");
        Ok(me)
    }

    /// Copies in the newest frame, if there is one newer than the last, waiting up to `wait`.
    fn take(&mut self, wait: Duration) -> Result<bool> {
        let guard = self.shared.latest.lock().unwrap();
        let (l, _) = self
            .shared
            .ready
            .wait_timeout_while(guard, wait, |l| l.seq == self.seen && l.ended.is_none())
            .unwrap();
        if let Some(e) = &l.ended {
            bail!("screen-cast stream ended: {e}");
        }
        if l.seq == self.seen {
            return Ok(false);
        }
        self.seen = l.seq;
        let (w, h) = (l.width as usize, l.height as usize);
        let resized = (w, h) != (self.frame.width as usize, self.frame.height as usize);
        if resized {
            let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
                bail!("{w}x{h} exceeds the RFB frame size limit");
            };
            self.frame = Frame {
                width: w16,
                height: h16,
                pixels: vec![0; w * h],
            };
        }
        let guard = crate::capture::ReadGuard::borrowed(&l.bytes, l.stride);
        crate::capture::cpu_source::copy_frame(&mut self.frame, &mut self.dirty, &guard, resized);
        Ok(!self.dirty.is_empty())
    }

    pub fn dirty_rects(&self) -> &[Rect] {
        &self.dirty
    }
}

impl Drop for PwFrames {
    fn drop(&mut self) {
        if let Some(q) = self.quit.take() {
            let _ = q.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl FrameSource for PwFrames {
    fn size(&self) -> (u16, u16) {
        (self.frame.width, self.frame.height)
    }

    fn advance(&mut self) -> bool {
        if self.ended.is_some() {
            return false;
        }
        match self.take(POLL) {
            Ok(changed) => changed,
            Err(e) => {
                self.ended = Some(format!(
                    "the desktop stopped sharing the screen ({e:#}); GNOME does this when \
                     its screen locks or blanks"
                ));
                false
            }
        }
    }

    fn ended(&self) -> Option<String> {
        self.ended.clone().or_else(|| self.keep.ended())
    }

    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn damage(&self) -> Vec<(u16, u16, u16, u16)> {
        let clamp = |v: u32| v.min(u16::MAX as u32) as u16;
        self.dirty
            .iter()
            .map(|r| (clamp(r.x), clamp(r.y), clamp(r.width), clamp(r.height)))
            .collect()
    }
}

#[derive(Default)]
struct Format {
    width: u32,
    height: u32,
    /// The source has an alpha channel (BGRA); it is ignored either way.
    ok: bool,
    cursor_meta_seen: bool,
    cursor_meta_missing: bool,
}

fn run(
    node: u32,
    size: Option<(u32, u32)>,
    shared: Arc<Shared>,
    cursor: Arc<CursorCell>,
    quit: pw::channel::Receiver<()>,
    started: &std::sync::mpsc::Sender<Result<()>>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).context("PipeWire main loop")?;
    let context = pw::context::ContextRc::new(&mainloop, None).context("PipeWire context")?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;
    let stream = pw::stream::StreamRc::new(
        core,
        "ennyn-vnc",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .context("PipeWire stream")?;

    let ml = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| ml.quit());

    let ended = shared.clone();
    let ml = mainloop.clone();
    let process_shared = shared.clone();
    let meta = cursor_meta_pod()?;
    let _listener = stream
        .add_local_listener_with_user_data(Format::default())
        .state_changed(move |_, _, old, new| {
            debug!(?old, ?new, "PipeWire stream state");
            let why = match new {
                pw::stream::StreamState::Error(e) => Some(e),
                pw::stream::StreamState::Unconnected => Some("disconnected".into()),
                _ => None,
            };
            if let Some(why) = why {
                warn!("PipeWire stream stopped: {why}");
                ended.latest.lock().unwrap().ended = Some(why);
                ended.ready.notify_all();
                ml.quit();
            }
        })
        .param_changed(move |stream, fmt, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let format = info.format();
            fmt.ok = matches!(
                format,
                spa::param::video::VideoFormat::BGRx | spa::param::video::VideoFormat::BGRA
            );
            fmt.width = info.size().width;
            fmt.height = info.size().height;
            info!(
                ?format,
                width = fmt.width,
                height = fmt.height,
                "PipeWire format"
            );
            if !fmt.ok {
                warn!(?format, "unsupported PipeWire pixel format");
            }
            // Ask for the cursor as metadata; without it the viewer keeps the theme's arrow.
            match Pod::from_bytes(&meta) {
                Some(pod) => match stream.update_params(&mut [pod]) {
                    Ok(()) => debug!("asked for cursor metadata"),
                    Err(e) => warn!("PipeWire refused the cursor metadata request: {e}"),
                },
                None => warn!("the cursor metadata request is not a valid pod"),
            }
        })
        .process(move |stream, fmt| {
            // SAFETY: the buffer goes back to the stream when `held` drops, and is used only
            // until then.
            let held = unsafe { Held::dequeue(stream) };
            let Some(held) = held else { return };
            match held.cursor_region() {
                Some(region) => {
                    if !fmt.cursor_meta_seen {
                        fmt.cursor_meta_seen = true;
                        debug!(size = region.len(), "cursor metadata present");
                    }
                    if let Some(img) = cursor_image(region) {
                        cursor.publish(img);
                    }
                }
                None if !fmt.cursor_meta_missing => {
                    fmt.cursor_meta_missing = true;
                    debug!("a buffer without cursor metadata");
                }
                None => {}
            }
            if !fmt.ok || fmt.width == 0 {
                return;
            }
            let Some((bytes, offset, size, stride)) = held.first_data() else {
                return;
            };
            if size == 0 {
                // A cursor-only or empty update: nothing new on screen.
                return;
            }
            let stride = if stride > 0 {
                stride as usize
            } else {
                fmt.width as usize * 4
            };
            let need = stride * (fmt.height as usize - 1) + fmt.width as usize * 4;
            let Some(src) = bytes.get(offset..offset + need) else {
                debug!(offset, need, have = bytes.len(), "short PipeWire buffer");
                return;
            };
            let mut l = process_shared.latest.lock().unwrap();
            l.bytes.clear();
            l.bytes.extend_from_slice(src);
            l.width = fmt.width;
            l.height = fmt.height;
            l.stride = stride;
            l.seq += 1;
            drop(l);
            process_shared.ready.notify_all();
        })
        .register()
        .context("PipeWire stream listener")?;

    let format = format_pod(size)?;
    let mut params = [Pod::from_bytes(&format).context("format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .with_context(|| format!("connecting to PipeWire node {node}"))?;
    let _ = started.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

/// A dequeued buffer, given back to the stream when dropped. The safe `Buffer` wrapper does
/// not say how big a metadata region is, which the cursor bitmap needs for bounds checks.
struct Held<'s> {
    stream: &'s pw::stream::Stream,
    raw: *mut pw::sys::pw_buffer,
    buf: &'s spa::sys::spa_buffer,
}

impl<'s> Held<'s> {
    /// # Safety
    /// Call only from the stream's process callback.
    unsafe fn dequeue(stream: &'s pw::stream::Stream) -> Option<Self> {
        // SAFETY: the caller is in the process callback; the buffer stays valid until it is
        // queued again in Drop.
        unsafe {
            let raw = stream.dequeue_raw_buffer();
            if raw.is_null() {
                return None;
            }
            match (*raw).buffer.as_ref() {
                Some(buf) => Some(Self { stream, raw, buf }),
                None => {
                    stream.queue_raw_buffer(raw);
                    None
                }
            }
        }
    }

    /// The cursor metadata region, with its true size.
    fn cursor_region(&self) -> Option<&[u8]> {
        if self.buf.metas.is_null() {
            return None;
        }
        // SAFETY: `metas` holds `n_metas` entries, each pointing at `size` bytes.
        let metas =
            unsafe { std::slice::from_raw_parts(self.buf.metas, self.buf.n_metas as usize) };
        metas
            .iter()
            .find(|m| m.type_ == spa::sys::SPA_META_Cursor && !m.data.is_null())
            .map(|m| unsafe { std::slice::from_raw_parts(m.data.cast::<u8>(), m.size as usize) })
    }

    /// The mapped bytes of the first data plane, with the chunk's offset, size and stride.
    fn first_data(&self) -> Option<(&[u8], usize, usize, i32)> {
        if self.buf.datas.is_null() || self.buf.n_datas == 0 {
            return None;
        }
        // SAFETY: `datas` holds `n_datas` entries; with MAP_BUFFERS `data` is mapped for
        // `maxsize` bytes, and `chunk` points at the plane's chunk.
        unsafe {
            let d = &*self.buf.datas;
            if d.data.is_null() || d.chunk.is_null() {
                return None;
            }
            let c = &*d.chunk;
            let bytes = std::slice::from_raw_parts(d.data.cast::<u8>(), d.maxsize as usize);
            Some((bytes, c.offset as usize, c.size as usize, c.stride))
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        // SAFETY: `raw` came from this stream's dequeue and is given back once.
        unsafe { self.stream.queue_raw_buffer(self.raw) };
    }
}

/// The new cursor image in a `SPA_META_Cursor` region, if it carries one. A bitmap with no
/// pixel data means the cursor is hidden, given as one transparent pixel.
fn cursor_image(region: &[u8]) -> Option<CursorImage> {
    use spa::sys::{spa_meta_bitmap, spa_meta_cursor};
    let cursor_len = std::mem::size_of::<spa_meta_cursor>();
    let bitmap_len = std::mem::size_of::<spa_meta_bitmap>();
    if region.len() < cursor_len {
        return None;
    }
    // SAFETY: the region holds at least a spa_meta_cursor; read unaligned to be safe.
    let c: spa_meta_cursor = unsafe { std::ptr::read_unaligned(region.as_ptr().cast()) };
    let bitmap_at = c.bitmap_offset as usize;
    if c.id == 0 || bitmap_at < cursor_len || bitmap_at + bitmap_len > region.len() {
        return None;
    }
    // SAFETY: the bitmap header lies inside the region, as checked above.
    let bitmap: spa_meta_bitmap =
        unsafe { std::ptr::read_unaligned(region[bitmap_at..].as_ptr().cast()) };
    if bitmap.format == 0 {
        return None;
    }
    let (w, h) = (bitmap.size.width, bitmap.size.height);
    if bitmap.offset == 0 || w == 0 || h == 0 {
        return Some(CursorImage {
            serial: 0,
            width: 1,
            height: 1,
            hotspot: (0, 0),
            pixels: vec![0],
        });
    }
    if w > CURSOR_MAX || h > CURSOR_MAX {
        return None;
    }
    let stride = if bitmap.stride > 0 {
        bitmap.stride as usize
    } else {
        w as usize * 4
    };
    let start = bitmap_at + bitmap.offset as usize;
    let len = stride * (h as usize - 1) + w as usize * 4;
    if stride < w as usize * 4 {
        return None;
    }
    let bytes = region.get(start..start + len)?;
    let pixels = convert_bitmap(bitmap.format, bytes, w as usize, h as usize, stride)?;
    let clamp = |v: i32, max: u32| v.clamp(0, max as i32 - 1) as u16;
    Some(CursorImage {
        serial: 0,
        width: w as u16,
        height: h as u16,
        hotspot: (clamp(c.hotspot.x, w), clamp(c.hotspot.y, h)),
        pixels,
    })
}

/// Premultiplied 32-bit pixels in a SPA video format, to straight `0xAARRGGBB`.
fn convert_bitmap(
    format: u32,
    bytes: &[u8],
    w: usize,
    h: usize,
    stride: usize,
) -> Option<Vec<u32>> {
    use spa::sys::{
        SPA_VIDEO_FORMAT_ABGR, SPA_VIDEO_FORMAT_ARGB, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_RGBA,
    };
    // Byte positions of A, R, G, B.
    let (a, r, g, b) = match format {
        SPA_VIDEO_FORMAT_RGBA => (3, 0, 1, 2),
        SPA_VIDEO_FORMAT_BGRA => (3, 2, 1, 0),
        SPA_VIDEO_FORMAT_ARGB => (0, 1, 2, 3),
        SPA_VIDEO_FORMAT_ABGR => (0, 3, 2, 1),
        _ => {
            debug!(format, "cursor bitmap in an unsupported format");
            return None;
        }
    };
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for p in bytes[y * stride..y * stride + w * 4].as_chunks::<4>().0 {
            let argb = u32::from(p[a]) << 24
                | u32::from(p[r]) << 16
                | u32::from(p[g]) << 8
                | u32::from(p[b]);
            out.push(unpremultiply(argb));
        }
    }
    Some(out)
}

/// Asks for cursor metadata of any size the producer picks (Mutter offers one fixed size,
/// KWin another), preferring room for a 384-pixel square bitmap.
fn cursor_meta_pod() -> Result<Vec<u8>> {
    let obj = spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa::sys::SPA_PARAM_Meta,
        properties: vec![
            spa::pod::Property::new(
                spa::sys::SPA_PARAM_META_type,
                spa::pod::Value::Id(spa::utils::Id(spa::sys::SPA_META_Cursor)),
            ),
            spa::pod::Property::new(
                spa::sys::SPA_PARAM_META_size,
                spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Range {
                        default: cursor_meta_size(384, 384),
                        min: cursor_meta_size(1, 1),
                        max: cursor_meta_size(CURSOR_MAX, CURSOR_MAX),
                    },
                ))),
            ),
        ],
    };
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| anyhow!("serializing the cursor meta pod: {e:?}"))?
    .0
    .into_inner())
}

/// BGRx or BGRA, any size, any rate, with no modifiers so the producer picks shared memory.
fn format_pod(size: Option<(u32, u32)>) -> Result<Vec<u8>> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::param::video::VideoFormat;
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA
        ),
        match size {
            Some((width, height)) => spa::pod::property!(
                FormatProperties::VideoSize,
                Rectangle,
                spa::utils::Rectangle { width, height }
            ),
            None => spa::pod::property!(
                FormatProperties::VideoSize,
                Choice,
                Range,
                Rectangle,
                spa::utils::Rectangle {
                    width: 1920,
                    height: 1080
                },
                spa::utils::Rectangle {
                    width: 1,
                    height: 1
                },
                spa::utils::Rectangle {
                    width: 16384,
                    height: 16384
                }
            ),
        },
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| anyhow!("serializing the format pod: {e:?}"))?
    .0
    .into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spa::sys::{spa_meta_bitmap, spa_meta_cursor, spa_point, spa_rectangle};

    /// A meta region as a compositor fills it: cursor, bitmap header, then pixels.
    fn region(format: u32, w: u32, h: u32, hotspot: (i32, i32), pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = vec![0u8; cursor_meta_size(64, 64) as usize];
        let cur_len = std::mem::size_of::<spa_meta_cursor>();
        let bmp_len = std::mem::size_of::<spa_meta_bitmap>();
        let cursor = spa_meta_cursor {
            id: 7,
            flags: 0,
            position: spa_point { x: 100, y: 100 },
            hotspot: spa_point {
                x: hotspot.0,
                y: hotspot.1,
            },
            bitmap_offset: cur_len as u32,
        };
        let bitmap = spa_meta_bitmap {
            format,
            size: spa_rectangle {
                width: w,
                height: h,
            },
            stride: (w * 4) as i32,
            offset: if pixels.is_empty() { 0 } else { bmp_len as u32 },
        };
        // SAFETY: both are plain C structs written into a buffer large enough for them.
        unsafe {
            std::ptr::write_unaligned(bytes.as_mut_ptr().cast(), cursor);
            std::ptr::write_unaligned(bytes.as_mut_ptr().add(cur_len).cast(), bitmap);
        }
        for (i, p) in pixels.iter().enumerate() {
            let at = cur_len + bmp_len + i * 4;
            bytes[at..at + 4].copy_from_slice(p);
        }
        bytes
    }

    fn image_of(region: &[u8]) -> Option<CursorImage> {
        cursor_image(region)
    }

    #[test]
    fn cursor_meta_request_is_a_valid_pod() {
        let bytes = cursor_meta_pod().unwrap();
        let pod = Pod::from_bytes(&bytes).expect("a pod");
        assert!(pod.is_object());
    }

    #[test]
    fn reads_an_rgba_cursor_bitmap() {
        // Opaque red, then half-transparent white (premultiplied: 0x80 0x80 0x80 0x80).
        let r = region(
            spa::sys::SPA_VIDEO_FORMAT_RGBA,
            2,
            1,
            (1, 0),
            &[[0xff, 0, 0, 0xff], [0x80, 0x80, 0x80, 0x80]],
        );
        let img = image_of(&r).unwrap();
        assert_eq!((img.width, img.height, img.hotspot), (2, 1, (1, 0)));
        assert_eq!(img.pixels, [0xffff_0000, 0x80ff_ffff]);
    }

    #[test]
    fn reads_bgra_and_clamps_the_hotspot() {
        let r = region(
            spa::sys::SPA_VIDEO_FORMAT_BGRA,
            1,
            1,
            (5, -3),
            &[[0x10, 0x20, 0x30, 0xff]],
        );
        let img = image_of(&r).unwrap();
        assert_eq!(img.pixels, [0xff30_2010]);
        assert_eq!(img.hotspot, (0, 0));
    }

    #[test]
    fn no_pixels_means_a_hidden_cursor_and_no_bitmap_means_no_change() {
        let hidden = region(spa::sys::SPA_VIDEO_FORMAT_RGBA, 24, 24, (0, 0), &[]);
        assert_eq!(image_of(&hidden).unwrap().pixels, [0]);
        let mut unchanged = region(spa::sys::SPA_VIDEO_FORMAT_RGBA, 1, 1, (0, 0), &[[9; 4]]);
        // A position-only update: bitmap_offset 0.
        let at = std::mem::offset_of!(spa_meta_cursor, bitmap_offset);
        unchanged[at..at + 4].copy_from_slice(&0u32.to_ne_bytes());
        assert_eq!(image_of(&unchanged), None);
        let no_format = region(0, 1, 1, (0, 0), &[[1, 1, 1, 1]]);
        assert_eq!(image_of(&no_format), None, "format 0 carries no image");
    }

    #[test]
    fn oversized_or_unknown_bitmaps_are_ignored() {
        let big = region(
            spa::sys::SPA_VIDEO_FORMAT_RGBA,
            CURSOR_MAX + 1,
            1,
            (0, 0),
            &[[1; 4]],
        );
        assert_eq!(image_of(&big), None);
        let yuv = region(spa::sys::SPA_VIDEO_FORMAT_I420, 1, 1, (0, 0), &[[1; 4]]);
        assert_eq!(image_of(&yuv), None);
    }
}
