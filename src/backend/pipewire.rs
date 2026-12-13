//! Frames from a PipeWire screen-cast stream, as GNOME and KDE hand them out.
//!
//! The PipeWire loop runs on a thread of its own and keeps only the newest frame; `advance`
//! converts it on the caller's thread, finding the changed rows the same way the Hyprland
//! capture does. Only shared-memory buffers in BGRx or BGRA are asked for, which both
//! compositors offer when the consumer lists no DMA-BUF modifiers.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use tracing::{debug, info, warn};

use crate::encode::Rect;
use crate::source::{Frame, FrameSource};

/// How long `new` waits for the compositor's first frame.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// How long `advance` waits for a new frame before reporting no change.
const POLL: Duration = Duration::from_millis(5);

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
    pub fn new(node: u32, keep: Box<dyn Keep>) -> Result<Self> {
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
                if let Err(e) = run(node, thread_shared.clone(), quit_rx, &started_tx) {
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
}

fn run(
    node: u32,
    shared: Arc<Shared>,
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
        .param_changed(|_, fmt, id, param| {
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
        })
        .process(move |stream, fmt| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            if !fmt.ok || fmt.width == 0 {
                return;
            }
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let (offset, size, stride) = {
                let c = d.chunk();
                (c.offset() as usize, c.size() as usize, c.stride())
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
            let Some(bytes) = d.data() else { return };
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

    let format = format_pod()?;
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

/// BGRx or BGRA, any size, any rate, with no modifiers so the producer picks shared memory.
fn format_pod() -> Result<Vec<u8>> {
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
        spa::pod::property!(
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
