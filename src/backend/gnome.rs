//! GNOME: Mutter's own remote-desktop and screen-cast D-Bus services, the ones
//! gnome-remote-desktop uses. They ask nothing of the user and need no portal.
//!
//! One remote-desktop session runs per logged-in viewer, linked to a screen-cast stream of the
//! shared monitor. Frames arrive over PipeWire, input goes back as `Notify*` calls on that
//! session, and the clipboard follows the newest session (Mutter has no clipboard access
//! outside one). All D-Bus work happens on one thread with its own Tokio runtime; callers
//! send it commands.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zbus::{Connection, OwnedFd, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use super::Monitor;
use crate::clipboard::{ClipContent, ClipboardBackend, mime};
use crate::input::InputSink;
use crate::input::desktop::{DesktopInput, Injector, Key};
use crate::input::keyboard::KeyboardConfig;
use crate::input::pointer::{Axis, AxisSource, PtrAction};
use crate::source::FrameSource;

const RD_NAME: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const SC_NAME: &str = "org.gnome.Mutter.ScreenCast";
const SC_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const SC_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const SC_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
const DC_NAME: &str = "org.gnome.Mutter.DisplayConfig";
const DC_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

/// How long Mutter has to announce the PipeWire node after `Start`.
const STREAM_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a clipboard read may take, all types together.
const READ_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a paste of promised data waits for the viewer to send it.
const PROMISE_TIMEOUT: Duration = Duration::from_secs(5);

// NotifyPointerAxis flags.
const AXIS_FINISH: u32 = 1 << 0;
const AXIS_SOURCE_WHEEL: u32 = 1 << 1;
const AXIS_SOURCE_FINGER: u32 = 1 << 2;

/// Is Mutter's remote-desktop service on the session bus?
pub fn available() -> bool {
    block_on(async {
        let conn = Connection::session().await?;
        let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
        Ok(dbus.name_has_owner(RD_NAME.try_into()?).await?)
    })
    .unwrap_or(false)
}

/// Runs `f` on a throwaway single-threaded runtime, for the few calls made before the
/// service thread exists (or from `check`).
pub(super) fn block_on<T: Send>(
    f: impl std::future::Future<Output = Result<T>> + Send,
) -> Result<T> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(f)
        })
        .join()
        .map_err(|_| anyhow!("D-Bus thread panicked"))?
    })
}

type Mode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedVariant>,
);
type Spec = (String, String, String, String);
type PhysMonitor = (Spec, Vec<Mode>, HashMap<String, OwnedVariant>);
type LogicalMonitor = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<Spec>,
    HashMap<String, OwnedVariant>,
);
type State = (
    u32,
    Vec<PhysMonitor>,
    Vec<LogicalMonitor>,
    HashMap<String, OwnedVariant>,
);

/// Monitors from `DisplayConfig.GetCurrentState`. The primary monitor stands in for
/// Hyprland's focused one.
pub fn monitors() -> Result<Vec<Monitor>> {
    let state: State = block_on(async {
        let conn = Connection::session().await?;
        let p = Proxy::new(&conn, DC_NAME, DC_PATH, DC_NAME).await?;
        Ok(p.call("GetCurrentState", &()).await?)
    })
    .context("asking Mutter for the monitor layout")?;
    Ok(parse_monitors(&state))
}

fn flag(props: &HashMap<String, OwnedVariant>, key: &str) -> bool {
    props
        .get(key)
        .and_then(|v| bool::try_from(v.try_clone().ok()?).ok())
        .unwrap_or(false)
}

/// A string list as Mutter sends it: `as`, or (GNOME 50) `(as)`.
fn string_list(v: &OwnedVariant) -> Vec<String> {
    let Ok(v) = v.try_clone() else {
        return Vec::new();
    };
    let v = Variant::from(v);
    if let Ok(list) = v.try_clone().and_then(|v| v.downcast::<Vec<String>>()) {
        return list;
    }
    v.downcast::<(Vec<String>,)>()
        .map(|(list,)| list)
        .unwrap_or_default()
}

fn parse_monitors(state: &State) -> Vec<Monitor> {
    let (_, phys, logical, _) = state;
    phys.iter()
        .map(|(spec, modes, _)| {
            let (width, height) = modes
                .iter()
                .find(|m| flag(&m.6, "is-current"))
                .map_or((0, 0), |m| (m.1, m.2));
            let lm = logical.iter().find(|l| l.5.iter().any(|s| s.0 == spec.0));
            Monitor {
                name: spec.0.clone(),
                width: width.max(0) as u32,
                height: height.max(0) as u32,
                x: lm.map_or(0, |l| l.0),
                y: lm.map_or(0, |l| l.1),
                scale: lm.map_or(1.0, |l| l.2),
                focused: lm.is_some_and(|l| l.4),
                disabled: lm.is_none(),
            }
        })
        .collect()
}

enum Cmd {
    Start {
        connector: String,
        closed: Closed,
        reply: std::sync::mpsc::Sender<Result<(u64, u32)>>,
    },
    Stop(u64),
    Key(u64, Key, bool),
    Pointer(u64, Vec<PtrAction>),
    ClipRead(std::sync::mpsc::Sender<Result<ClipContent>>),
    ClipSet(ClipContent, Vec<&'static str>),
    // From the per-session signal tasks.
    Closed(u64),
    OwnerChanged(u64, Vec<String>, bool),
    Transfer(u64, String, u32),
}

/// Set with the reason when Mutter closes a session.
type Closed = Arc<Mutex<Option<String>>>;

#[derive(Default)]
struct ClipShared {
    serial: AtomicU64,
    offered: Mutex<Vec<&'static str>>,
    data_request: AtomicBool,
}

/// Handle to the Mutter service thread; cheap to clone.
#[derive(Clone)]
pub struct Gnome {
    tx: mpsc::UnboundedSender<Cmd>,
    clip: Arc<ClipShared>,
    /// The newest live session, which input is created for.
    active: Arc<Mutex<Option<u64>>>,
}

impl Gnome {
    pub fn start(clipboard: bool) -> Result<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let clip = Arc::new(ClipShared::default());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let svc_tx = tx.clone();
        let svc_clip = clip.clone();
        std::thread::Builder::new()
            .name("mutter".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.into()));
                        return;
                    }
                };
                rt.block_on(async move {
                    let conn = match Connection::session().await {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e.into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    Service {
                        conn,
                        tx: svc_tx,
                        clip: svc_clip,
                        clipboard,
                        sessions: HashMap::new(),
                        next_id: 1,
                        own: None,
                        offered_names: Vec::new(),
                        pending: Vec::new(),
                    }
                    .run(rx)
                    .await;
                });
            })
            .context("starting the Mutter thread")?;
        ready_rx
            .recv()
            .map_err(|_| anyhow!("the Mutter thread stopped"))?
            .context("connecting to the session bus")?;
        Ok(Self {
            tx,
            clip,
            active: Arc::default(),
        })
    }

    /// Starts a session sharing `connector` and returns its frames.
    /// A stream of monitor `connector`, or with an empty connector a virtual monitor of
    /// `size`.
    pub fn frames(
        &self,
        connector: &str,
        cursor: Arc<super::CursorCell>,
        size: Option<(u32, u32)>,
    ) -> Result<Box<dyn FrameSource>> {
        let (reply, rx) = std::sync::mpsc::channel();
        let closed = Closed::default();
        self.tx
            .send(Cmd::Start {
                connector: connector.to_string(),
                closed: closed.clone(),
                reply,
            })
            .map_err(|_| anyhow!("the Mutter thread stopped"))?;
        let (id, node) = rx
            .recv_timeout(STREAM_TIMEOUT * 2)
            .map_err(|_| anyhow!("Mutter did not start a screen cast"))??;
        *self.active.lock().unwrap() = Some(id);
        let guard = SessionGuard {
            id,
            tx: self.tx.clone(),
            closed,
        };
        Ok(Box::new(super::pipewire::PwFrames::new(
            node,
            Box::new(guard),
            cursor,
            size,
        )?))
    }

    /// Input for the newest session; call after `frames`.
    pub fn input(
        &self,
        keyboard: KeyboardConfig,
        width: u32,
        height: u32,
    ) -> Result<Box<dyn InputSink>> {
        let id = self
            .active
            .lock()
            .unwrap()
            .context("no screen-cast session to send input to")?;
        let inj = MutterInput {
            id,
            tx: self.tx.clone(),
        };
        Ok(Box::new(DesktopInput::new(inj, keyboard, width, height)))
    }
}

/// Stops the Mutter session when the frame source goes away.
struct SessionGuard {
    id: u64,
    tx: mpsc::UnboundedSender<Cmd>,
    closed: Closed,
}

impl super::pipewire::Keep for SessionGuard {
    fn ended(&self) -> Option<String> {
        self.closed.lock().unwrap().clone()
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop(self.id));
    }
}

struct MutterInput {
    id: u64,
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Injector for MutterInput {
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        self.tx
            .send(Cmd::Key(self.id, key, down))
            .map_err(|_| anyhow!("the Mutter thread stopped"))
    }

    fn pointer(&mut self, actions: &[PtrAction]) -> Result<()> {
        self.tx
            .send(Cmd::Pointer(self.id, actions.to_vec()))
            .map_err(|_| anyhow!("the Mutter thread stopped"))
    }
}

impl ClipboardBackend for Gnome {
    fn serial(&self) -> u64 {
        self.clip.serial.load(Ordering::SeqCst)
    }

    fn offered(&self) -> Vec<&'static str> {
        self.clip.offered.lock().unwrap().clone()
    }

    fn read(&self) -> Result<ClipContent> {
        let (reply, rx) = std::sync::mpsc::channel();
        self.tx
            .send(Cmd::ClipRead(reply))
            .map_err(|_| anyhow!("the Mutter thread stopped"))?;
        rx.recv_timeout(READ_TIMEOUT)
            .map_err(|_| anyhow!("clipboard read timed out"))?
    }

    fn set(&self, content: ClipContent) -> Result<()> {
        self.tx
            .send(Cmd::ClipSet(content, Vec::new()))
            .map_err(|_| anyhow!("the Mutter thread stopped"))
    }

    fn set_promised(&self, types: Vec<&'static str>) -> Result<()> {
        self.tx
            .send(Cmd::ClipSet(ClipContent::default(), types))
            .map_err(|_| anyhow!("the Mutter thread stopped"))
    }

    fn take_data_request(&self) -> bool {
        self.clip.data_request.swap(false, Ordering::SeqCst)
    }
}

struct Session {
    rd: Proxy<'static>,
    /// The screen-cast stream's object path, which absolute pointer motion names.
    stream: String,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    closed: Closed,
}

/// What the viewer last put on the clipboard: data, or types it promised to send on paste.
struct Own {
    content: ClipContent,
    promised: Vec<&'static str>,
}

struct Service {
    conn: Connection,
    tx: mpsc::UnboundedSender<Cmd>,
    clip: Arc<ClipShared>,
    clipboard: bool,
    sessions: HashMap<u64, Session>,
    next_id: u64,
    own: Option<Own>,
    /// The MIME names the desktop's clipboard owner offers, as it spells them.
    offered_names: Vec<String>,
    /// Pastes of promised data waiting for it: (session, canonical type, serial, asked at).
    pending: Vec<(u64, &'static str, u32, std::time::Instant)>,
}

impl Service {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            let cmd = tokio::select! {
                c = rx.recv() => match c {
                    Some(c) => c,
                    None => break,
                },
                _ = tick.tick() => {
                    self.expire_pending().await;
                    continue;
                }
            };
            if let Err(e) = self.handle(cmd).await {
                warn!("Mutter: {e:#}");
            }
        }
        for id in self.sessions.keys().copied().collect::<Vec<_>>() {
            self.stop(id).await;
        }
    }

    async fn handle(&mut self, cmd: Cmd) -> Result<()> {
        match cmd {
            Cmd::Start {
                connector,
                closed,
                reply,
            } => {
                let r = self.start(&connector, closed).await;
                let _ = reply.send(r);
            }
            Cmd::Stop(id) => self.stop(id).await,
            Cmd::Closed(id) => {
                if let Some(s) = self.sessions.remove(&id) {
                    info!(id, "Mutter closed the remote-desktop session");
                    s.tasks.iter().for_each(|t| t.abort());
                    *s.closed.lock().unwrap() = Some(
                        "GNOME ended the screen sharing session; it does this when the screen \
                         locks or blanks"
                            .into(),
                    );
                }
            }
            Cmd::Key(id, key, down) => {
                let Some(s) = self.sessions.get(&id) else {
                    return Ok(());
                };
                match key {
                    Key::Code(c) => {
                        s.rd.call_noreply("NotifyKeyboardKeycode", &(c, down))
                            .await?
                    }
                    Key::Sym(k) => {
                        s.rd.call_noreply("NotifyKeyboardKeysym", &(k, down))
                            .await?
                    }
                }
            }
            Cmd::Pointer(id, actions) => {
                let Some(s) = self.sessions.get(&id) else {
                    return Ok(());
                };
                pointer(s, &actions).await?;
            }
            Cmd::ClipRead(reply) => {
                let r = self.clip_read().await;
                let _ = reply.send(r);
            }
            Cmd::ClipSet(content, promised) => self.clip_set(content, promised).await?,
            Cmd::OwnerChanged(id, types, ours) => {
                if Some(id) != self.newest() || ours {
                    return Ok(());
                }
                self.own = None;
                let mut offered: Vec<&'static str> =
                    types.iter().filter_map(|t| mime::canonical(t)).collect();
                offered.sort_unstable();
                offered.dedup();
                debug!(?offered, raw = ?types, "desktop clipboard changed");
                *self.clip.offered.lock().unwrap() = offered;
                self.offered_names = types;
                self.clip.serial.fetch_add(1, Ordering::SeqCst);
            }
            Cmd::Transfer(id, mime_type, serial) => self.transfer(id, &mime_type, serial).await?,
        }
        Ok(())
    }

    fn newest(&self) -> Option<u64> {
        self.sessions.keys().max().copied()
    }

    async fn start(&mut self, connector: &str, closed: Closed) -> Result<(u64, u32)> {
        let conn = &self.conn;
        let rd_mgr = Proxy::new(conn, RD_NAME, RD_PATH, RD_NAME)
            .await
            .context("Mutter's remote-desktop service")?;
        let rd_path: OwnedObjectPath = match rd_mgr.call("CreateSession", &()).await {
            Ok(p) => p,
            Err(e) if e.to_string().contains("inhibited") => bail!(
                "GNOME refuses screen sharing while the screen is locked or blanked; wake or \
                 unlock it at the machine, and for unattended use set Screen Blank to Never \
                 and turn off Automatic Screen Lock"
            ),
            Err(e) => return Err(e).context("creating a remote-desktop session"),
        };
        let rd = Proxy::new_owned(conn.clone(), RD_NAME, rd_path, RD_SESSION).await?;
        let session_id: String = rd.get_property("SessionId").await?;

        let sc_mgr = Proxy::new(conn, SC_NAME, SC_PATH, SC_NAME).await?;
        let mut props: HashMap<&str, Variant> = HashMap::new();
        props.insert(
            "remote-desktop-session-id",
            Variant::new(session_id.as_str()),
        );
        let sc_path: OwnedObjectPath = sc_mgr
            .call("CreateSession", &(props,))
            .await
            .context("creating a screen-cast session")?;
        let sc = Proxy::new_owned(conn.clone(), SC_NAME, sc_path, SC_SESSION).await?;
        let mut rec: HashMap<&str, Variant> = HashMap::new();
        // Metadata: the cursor image comes beside the picture, not in it, and the viewer
        // draws it at its own mouse position.
        rec.insert("cursor-mode", Variant::new(2u32));
        let stream_path: OwnedObjectPath = if connector.is_empty() {
            // A virtual monitor; its size is what the PipeWire format asks for.
            rec.insert("is-platform", Variant::new(true));
            sc.call("RecordVirtual", &(rec,))
                .await
                .context("creating a virtual monitor")?
        } else {
            sc.call("RecordMonitor", &(connector, rec))
                .await
                .with_context(|| format!("recording monitor {connector}"))?
        };
        let stream =
            Proxy::new_owned(conn.clone(), SC_NAME, stream_path.clone(), SC_STREAM).await?;
        let mut added = stream.receive_signal("PipeWireStreamAdded").await?;

        rd.call::<_, _, ()>("Start", &())
            .await
            .context("starting the remote-desktop session")?;
        let node: u32 = match tokio::time::timeout(STREAM_TIMEOUT, added.next()).await {
            Ok(Some(msg)) => msg.body().deserialize::<(u32,)>()?.0,
            _ => {
                let _ = rd.call_noreply("Stop", &()).await;
                bail!("Mutter announced no PipeWire stream");
            }
        };

        let id = self.next_id;
        self.next_id += 1;
        let mut tasks = Vec::new();
        let tx = self.tx.clone();
        let mut closed_signal = rd.receive_signal("Closed").await?;
        tasks.push(tokio::spawn(async move {
            if closed_signal.next().await.is_some() {
                let _ = tx.send(Cmd::Closed(id));
            }
        }));
        if self.clipboard {
            match self.enable_clipboard(id, &rd, &mut tasks).await {
                Ok(()) => {}
                Err(e) => warn!("clipboard sharing is off for this session: {e:#}"),
            }
        }
        info!(id, connector, node, "Mutter screen cast started");
        self.sessions.insert(
            id,
            Session {
                rd,
                stream: stream_path.as_str().to_string(),
                tasks,
                closed,
            },
        );
        Ok((id, node))
    }

    async fn enable_clipboard(
        &self,
        id: u64,
        rd: &Proxy<'static>,
        tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) -> Result<()> {
        let mut owner = rd.receive_signal("SelectionOwnerChanged").await?;
        let mut transfer = rd.receive_signal("SelectionTransfer").await?;
        let empty: HashMap<&str, Variant> = HashMap::new();
        rd.call::<_, _, ()>("EnableClipboard", &(empty,)).await?;
        let tx = self.tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(msg) = owner.next().await {
                let Ok((opts,)) = msg.body().deserialize::<(HashMap<String, OwnedVariant>,)>()
                else {
                    continue;
                };
                let types = opts.get("mime-types").map(string_list).unwrap_or_default();
                let ours = flag(&opts, "session-is-owner");
                let _ = tx.send(Cmd::OwnerChanged(id, types, ours));
            }
        }));
        let tx = self.tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(msg) = transfer.next().await {
                if let Ok((m, serial)) = msg.body().deserialize::<(String, u32)>() {
                    let _ = tx.send(Cmd::Transfer(id, m, serial));
                }
            }
        }));
        Ok(())
    }

    async fn stop(&mut self, id: u64) {
        let Some(s) = self.sessions.remove(&id) else {
            return;
        };
        s.tasks.iter().for_each(|t| t.abort());
        if let Err(e) = s.rd.call::<_, _, ()>("Stop", &()).await {
            debug!("stopping the Mutter session: {e}");
        }
        self.pending.retain(|p| p.0 != id);
        info!(id, "Mutter screen cast stopped");
    }

    async fn clip_read(&self) -> Result<ClipContent> {
        if let Some(own) = &self.own {
            return Ok(own.content.clone());
        }
        let Some(s) = self.newest().and_then(|id| self.sessions.get(&id)) else {
            return Ok(ClipContent::default());
        };
        let mut out = ClipContent::default();
        for canonical in [mime::RTF, mime::HTML, mime::PNG, mime::JPEG, mime::TEXT] {
            let Some(name) = mime::offered_names(canonical)
                .into_iter()
                .find(|n| self.offered_names.iter().any(|o| o == n))
            else {
                continue;
            };
            let fd: OwnedFd = match s.rd.call("SelectionRead", &(name,)).await {
                Ok(fd) => fd,
                Err(e) => {
                    warn!(mime = canonical, "clipboard read failed: {e}");
                    continue;
                }
            };
            let fd: std::os::fd::OwnedFd = fd.into();
            let read = tokio::task::spawn_blocking(move || {
                crate::clipboard::wayland::read_fd(fd, crate::clipboard::proto::MAX_UNCOMPRESSED)
            })
            .await?;
            match read {
                Ok(data) => out.0.push((canonical.to_string(), data)),
                Err(e) => warn!(mime = canonical, "clipboard read failed: {e:#}"),
            }
        }
        debug!(summary = ?out.summary(), "read desktop clipboard");
        Ok(out)
    }

    async fn clip_set(&mut self, content: ClipContent, promised: Vec<&'static str>) -> Result<()> {
        let types: Vec<&'static str> = if promised.is_empty() {
            content
                .0
                .iter()
                .filter_map(|(m, _)| mime::canonical(m))
                .collect()
        } else {
            promised.clone()
        };
        let had_promise = self.own.as_ref().is_some_and(|o| !o.promised.is_empty());
        let fulfils = had_promise && promised.is_empty();
        self.own = Some(Own { content, promised });
        if fulfils {
            // Data for a promise: answer the pastes waiting on it, keep the selection.
            for (id, m, serial, _) in std::mem::take(&mut self.pending) {
                self.write(id, m, serial).await;
            }
            return Ok(());
        }
        let Some(s) = self.newest().and_then(|id| self.sessions.get(&id)) else {
            return Ok(());
        };
        let names: Vec<&str> = types.iter().flat_map(|t| mime::offered_names(t)).collect();
        let mut opts: HashMap<&str, Variant> = HashMap::new();
        opts.insert("mime-types", Variant::new(names));
        s.rd.call::<_, _, ()>("SetSelection", &(opts,))
            .await
            .context("taking the desktop clipboard")?;
        debug!(?types, "took the desktop clipboard");
        Ok(())
    }

    async fn transfer(&mut self, id: u64, mime_type: &str, serial: u32) -> Result<()> {
        let Some(m) = mime::canonical(mime_type) else {
            return self.write_done(id, serial, false).await;
        };
        match &self.own {
            Some(own) if own.content.get(m).is_some() => self.write(id, m, serial).await,
            Some(own) if own.promised.contains(&m) => {
                self.pending
                    .push((id, m, serial, std::time::Instant::now()));
                self.clip.data_request.store(true, Ordering::SeqCst);
            }
            _ => self.write_done(id, serial, false).await?,
        }
        Ok(())
    }

    async fn write(&self, id: u64, m: &'static str, serial: u32) {
        let data = self
            .own
            .as_ref()
            .and_then(|o| o.content.get(m))
            .map(<[u8]>::to_vec);
        let Some(s) = self.sessions.get(&id) else {
            return;
        };
        let r: Result<()> = async {
            let Some(data) = data else {
                bail!("no {m} data");
            };
            let fd: OwnedFd = s.rd.call("SelectionWrite", &(serial,)).await?;
            let fd: std::os::fd::OwnedFd = fd.into();
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                std::fs::File::from(fd).write_all(&data)
            })
            .await??;
            Ok(())
        }
        .await;
        if let Err(e) = &r {
            debug!("clipboard paste failed: {e:#}");
        }
        let _ = self.write_done(id, serial, r.is_ok()).await;
    }

    async fn write_done(&self, id: u64, serial: u32, ok: bool) -> Result<()> {
        if let Some(s) = self.sessions.get(&id) {
            s.rd.call::<_, _, ()>("SelectionWriteDone", &(serial, ok))
                .await?;
        }
        Ok(())
    }

    async fn expire_pending(&mut self) {
        let (old, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|p| p.3.elapsed() >= PROMISE_TIMEOUT);
        self.pending = keep;
        for (id, _, serial, _) in old {
            let _ = self.write_done(id, serial, false).await;
        }
    }
}

async fn pointer(s: &Session, actions: &[PtrAction]) -> Result<()> {
    let mut source = AXIS_SOURCE_WHEEL;
    for a in actions {
        match *a {
            PtrAction::Motion { x, y, .. } => {
                s.rd.call_noreply(
                    "NotifyPointerMotionAbsolute",
                    &(s.stream.as_str(), f64::from(x), f64::from(y)),
                )
                .await?
            }
            PtrAction::Button { code, pressed } => {
                s.rd.call_noreply("NotifyPointerButton", &(code as i32, pressed))
                    .await?
            }
            PtrAction::AxisSource(src) => {
                source = match src {
                    AxisSource::Wheel => AXIS_SOURCE_WHEEL,
                    AxisSource::Finger => AXIS_SOURCE_FINGER,
                }
            }
            PtrAction::AxisDiscrete { axis, steps, .. } => {
                let axis = match axis {
                    Axis::Vertical => 0u32,
                    Axis::Horizontal => 1u32,
                };
                s.rd.call_noreply("NotifyPointerAxisDiscrete", &(axis, steps))
                    .await?
            }
            PtrAction::Axis { axis, value } => {
                let (dx, dy) = match axis {
                    Axis::Vertical => (0.0, value),
                    Axis::Horizontal => (value, 0.0),
                };
                s.rd.call_noreply("NotifyPointerAxis", &(dx, dy, source))
                    .await?
            }
            PtrAction::AxisStop(_) => {
                s.rd.call_noreply("NotifyPointerAxis", &(0.0f64, 0.0f64, source | AXIS_FINISH))
                    .await?
            }
            PtrAction::Frame => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant_map(pairs: &[(&str, bool)]) -> HashMap<String, OwnedVariant> {
        pairs
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string(),
                    OwnedVariant::try_from(Variant::new(*v)).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn mime_types_plain_or_wrapped() {
        let plain = OwnedVariant::try_from(Variant::new(vec!["text/plain"])).unwrap();
        assert_eq!(string_list(&plain), ["text/plain"]);
        let wrapped = OwnedVariant::try_from(Variant::new((vec!["a", "b"],))).unwrap();
        assert_eq!(string_list(&wrapped), ["a", "b"]);
        let other = OwnedVariant::try_from(Variant::new(7u32)).unwrap();
        assert!(string_list(&other).is_empty());
    }

    #[test]
    fn monitors_from_display_state() {
        let spec = |c: &str| (c.to_string(), "v".into(), "p".into(), "s".into());
        let mode = |w, h, cur| {
            (
                format!("{w}x{h}"),
                w,
                h,
                60.0,
                1.0,
                vec![1.0],
                variant_map(&[("is-current", cur)]),
            )
        };
        let state: State = (
            1,
            vec![
                (
                    spec("DP-1"),
                    vec![mode(3840, 2160, false), mode(2560, 1440, true)],
                    HashMap::new(),
                ),
                (spec("HDMI-1"), vec![mode(1920, 1080, true)], HashMap::new()),
                (spec("DP-2"), vec![mode(1280, 720, false)], HashMap::new()),
            ],
            vec![
                (0, 0, 1.25, 0, false, vec![spec("DP-1")], HashMap::new()),
                (2048, 0, 1.0, 0, true, vec![spec("HDMI-1")], HashMap::new()),
            ],
            HashMap::new(),
        );
        let m = parse_monitors(&state);
        assert_eq!(m.len(), 3);
        assert_eq!((m[0].width, m[0].height, m[0].scale), (2560, 1440, 1.25));
        assert!(!m[0].focused && !m[0].disabled);
        assert_eq!((m[1].x, m[1].focused), (2048, true));
        assert!(m[2].disabled);
    }
}
