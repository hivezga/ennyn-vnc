//! KDE Plasma: KWin's own Wayland protocols, the ones krfb uses. `zkde_screencast_unstable_v1`
//! hands out a PipeWire stream of a monitor and `org_kde_kwin_fake_input` injects input; the
//! clipboard is the same ext-data-control code as on Hyprland.
//!
//! KWin offers the first two only to programs whose desktop file lists them in
//! `X-KDE-Wayland-Interfaces`, matched by executable path, so `register` installs one.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use tracing::{debug, info, warn};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1,
};

use super::Monitor;
use crate::input::InputSink;
use crate::input::desktop::{DesktopInput, Injector, Key};
use crate::input::keyboard::KeyboardConfig;
use crate::input::pointer::{Axis, PtrAction};
use crate::source::FrameSource;

#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    unused_imports,
    missing_docs
)]
#[allow(clippy::all)]
mod proto {
    pub mod screencast {
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/zkde-screencast-unstable-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/zkde-screencast-unstable-v1.xml");
    }
    pub mod fake_input {
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/fake-input.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/fake-input.xml");
    }
}

use proto::fake_input::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use proto::screencast::zkde_screencast_stream_unstable_v1::{
    self as sc_stream, ZkdeScreencastStreamUnstableV1,
};
use proto::screencast::zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1;

const KWIN_NAME: &str = "org.kde.KWin";
/// `zkde_screencast_unstable_v1` pointer mode: the cursor image as stream metadata.
const POINTER_METADATA: u32 = 4;
/// How long KWin has to create the PipeWire stream.
const STREAM_TIMEOUT: Duration = Duration::from_secs(5);
/// Wheel distance per notch, in the units KWin's own wheel events use.
const WHEEL_STEP: f64 = 15.0;
/// fake-input `keyboard_keysym`.
const KEYSYM_SINCE: u32 = 6;

/// Is KWin on the session bus?
pub fn available() -> bool {
    super::gnome::block_on(async {
        let conn = zbus::Connection::session().await?;
        let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
        Ok(dbus.name_has_owner(KWIN_NAME.try_into()?).await?)
    })
    .unwrap_or(false)
}

/// The desktop file that lets KWin hand this executable its screencast and fake-input
/// protocols. Written to `~/.local/share/applications` when missing or stale, then the
/// application cache is rebuilt so KWin sees it.
pub fn register() -> Result<()> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("finding this executable")?;
    let text = desktop_file(&exe);
    let dir = data_home()?.join("applications");
    let path = dir.join("ennyn-vnc.desktop");
    if std::fs::read_to_string(&path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
    info!(path = %path.display(), "registered with KWin for screen capture and input");
    match std::process::Command::new("kbuildsycoca6")
        .arg("--noincremental")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(s) if s.success() => {}
        Ok(s) => warn!("kbuildsycoca6 exited with {s}; KWin may not see the desktop file yet"),
        Err(e) => warn!("could not run kbuildsycoca6 ({e}); KWin may not see the desktop file yet"),
    }
    Ok(())
}

fn data_home() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".local/share"))
}

fn desktop_file(exe: &std::path::Path) -> String {
    let exe = exe.display().to_string();
    // KWin splits Exec like a shell does; quote a path with spaces.
    let exec = if exe.contains(char::is_whitespace) {
        format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        exe
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Ennyn-vnc\n\
         Comment=Screen Sharing server for macOS\n\
         Exec={exec} serve\n\
         NoDisplay=true\n\
         X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1,org_kde_kwin_fake_input\n"
    )
}

#[derive(Default, Debug)]
struct Output {
    name: Option<String>,
    mode: (i32, i32),
    logical_pos: (i32, i32),
    logical_size: (i32, i32),
}

#[derive(Default)]
struct State {
    outputs: Vec<(wl_output::WlOutput, Output)>,
    stream: Option<std::result::Result<u32, String>>,
}

impl State {
    fn output(&mut self, o: &wl_output::WlOutput) -> Option<&mut Output> {
        self.outputs
            .iter_mut()
            .find(|(w, _)| w == o)
            .map(|(_, o)| o)
    }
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

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        o: &wl_output::WlOutput,
        ev: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.output(o) else { return };
        match ev {
            wl_output::Event::Name { name } => out.name = Some(name),
            wl_output::Event::Mode {
                flags: wayland_client::WEnum::Value(f),
                width,
                height,
                ..
            } if f.contains(wl_output::Mode::Current) => out.mode = (width, height),
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, wl_output::WlOutput> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        ev: zxdg_output_v1::Event,
        o: &wl_output::WlOutput,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.output(o) else { return };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => out.logical_pos = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                out.logical_size = (width, height)
            }
            _ => {}
        }
    }
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        ev: sc_stream::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            sc_stream::Event::Created { node } => state.stream = Some(Ok(node)),
            sc_stream::Event::Failed { error } => state.stream = Some(Err(error)),
            sc_stream::Event::Closed => {
                debug!("KWin closed the screencast stream");
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore ZxdgOutputManagerV1);
delegate_noop!(State: ignore ZkdeScreencastUnstableV1);
delegate_noop!(State: ignore OrgKdeKwinFakeInput);

/// A connection with every output bound and described.
struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    globals: wayland_client::globals::GlobalList,
}

impl Session {
    fn open() -> Result<Self> {
        let conn = crate::display::connect_wayland()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let mut state = State::default();
        let xdg: Option<ZxdgOutputManagerV1> = globals.bind(&qh, 2..=3, ()).ok();
        for g in globals.contents().clone_list() {
            if g.interface == wl_output::WlOutput::interface().name {
                let o: wl_output::WlOutput =
                    globals.registry().bind(g.name, g.version.min(4), &qh, ());
                if let Some(x) = &xdg {
                    x.get_xdg_output(&o, &qh, o.clone());
                }
                state.outputs.push((o, Output::default()));
            }
        }
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        Ok(Self {
            conn,
            queue,
            state,
            globals,
        })
    }

    fn find(&self, name: &str) -> Option<&wl_output::WlOutput> {
        self.state
            .outputs
            .iter()
            .find(|(_, o)| o.name.as_deref() == Some(name))
            .map(|(w, _)| w)
    }
}

/// Monitors as KWin describes them over Wayland; KWin's active output stands in for
/// Hyprland's focused monitor.
pub fn monitors() -> Result<Vec<Monitor>> {
    let s = Session::open()?;
    let active: Option<String> = super::gnome::block_on(async {
        let conn = zbus::Connection::session().await?;
        let p = zbus::Proxy::new(&conn, KWIN_NAME, "/KWin", KWIN_NAME).await?;
        Ok(p.call("activeOutputName", &()).await?)
    })
    .ok();
    Ok(s.state
        .outputs
        .iter()
        .filter_map(|(_, o)| {
            let name = o.name.clone()?;
            let (w, h) = (o.mode.0.max(0) as u32, o.mode.1.max(0) as u32);
            let scale = if o.logical_size.0 > 0 {
                f64::from(o.mode.0) / f64::from(o.logical_size.0)
            } else {
                1.0
            };
            Some(Monitor {
                focused: active.as_deref() == Some(name.as_str()),
                name,
                width: w,
                height: h,
                x: o.logical_pos.0,
                y: o.logical_pos.1,
                scale,
                disabled: false,
            })
        })
        .collect())
}

/// Opens screencast streams and input for the selected monitor.
#[derive(Clone)]
pub struct Kde {
    selection: std::sync::Arc<super::Selection>,
}

impl Kde {
    pub fn new(selection: std::sync::Arc<super::Selection>) -> Self {
        Self { selection }
    }

    pub fn frames(
        &self,
        cursor: std::sync::Arc<super::CursorCell>,
    ) -> Result<Box<dyn FrameSource>> {
        let virtual_size = self.selection.virtual_size();
        let before = match virtual_size {
            Some(_) => monitors()?.into_iter().map(|m| m.name).collect(),
            None => Vec::new(),
        };
        let mut monitor = match virtual_size {
            Some((w, h)) => super::Monitor::virtual_display(w, h),
            None => self.selection.resolve()?,
        };
        let mut s = Session::open()?;
        let qh = s.queue.handle();
        let sc: ZkdeScreencastUnstableV1 = s.globals.bind(&qh, 1..=5, ()).map_err(|_| {
            anyhow!(
                "KWin does not offer zkde_screencast_unstable_v1 to this program; \
                 the desktop file from `register` is missing or KWin has not read it \
                 (log out and back in once)"
            )
        })?;
        let stream = match virtual_size {
            Some((w, h)) => {
                if sc.version() < 2 {
                    bail!("this KWin cannot create virtual displays (screencast version 1)");
                }
                sc.stream_virtual_output(
                    "Ennyn-vnc".into(),
                    w as i32,
                    h as i32,
                    1.0,
                    POINTER_METADATA,
                    &qh,
                    (),
                )
            }
            None => {
                let output = s
                    .find(&monitor.name)
                    .with_context(|| format!("no output named {}", monitor.name))?
                    .clone();
                sc.stream_output(&output, POINTER_METADATA, &qh, ())
            }
        };
        let deadline = Instant::now() + STREAM_TIMEOUT;
        let node = loop {
            s.queue.roundtrip(&mut s.state)?;
            match s.state.stream.take() {
                Some(Ok(node)) => break node,
                Some(Err(e)) => bail!("KWin refused the screencast: {e}"),
                None if Instant::now() > deadline => bail!("KWin created no screencast stream"),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        if virtual_size.is_some() {
            // Input goes to the new output's place in the layout.
            if let Some(m) = monitors()?.into_iter().find(|m| !before.contains(&m.name)) {
                monitor = m;
            }
            self.selection.set_resolved(monitor.clone());
        }
        info!(output = %monitor.name, node, "KWin screencast started");
        let keep = KwinStream {
            conn: s.conn,
            stream,
            _sc: sc,
            _queue: s.queue,
        };
        Ok(Box::new(super::pipewire::PwFrames::new(
            node,
            Box::new(keep),
            cursor,
            None,
        )?))
    }

    pub fn input(
        &self,
        keyboard: KeyboardConfig,
        width: u32,
        height: u32,
    ) -> Result<Box<dyn InputSink>> {
        let s = Session::open()?;
        let qh = s.queue.handle();
        let fi: OrgKdeKwinFakeInput = s.globals.bind(&qh, 4..=6, ()).map_err(|_| {
            anyhow!(
                "KWin does not offer org_kde_kwin_fake_input (version 4 or later) to this \
                 program; the desktop file from `register` is missing or KWin has not read it"
            )
        })?;
        fi.authenticate("Ennyn-vnc".into(), "Remote control from a Mac".into());
        s.conn.flush()?;
        if fi.version() < KEYSYM_SINCE {
            warn!(
                version = fi.version(),
                "this KWin cannot type characters by keysym; only keys with a fixed position work"
            );
        }
        let m = &self.selection.resolved()?;
        info!(output = %m.name, width, height, "input injection enabled");
        let inj = FakeInput {
            conn: s.conn,
            fi,
            _queue: s.queue,
            origin: (f64::from(m.x), f64::from(m.y)),
            logical: (
                f64::from(m.width) / m.scale.max(0.01),
                f64::from(m.height) / m.scale.max(0.01),
            ),
        };
        Ok(Box::new(DesktopInput::new(inj, keyboard, width, height)))
    }
}

/// Keeps KWin's stream open; closing it ends the PipeWire node.
struct KwinStream {
    conn: Connection,
    stream: ZkdeScreencastStreamUnstableV1,
    _sc: ZkdeScreencastUnstableV1,
    _queue: EventQueue<State>,
}

impl super::pipewire::Keep for KwinStream {}

impl Drop for KwinStream {
    fn drop(&mut self) {
        self.stream.close();
        let _ = self.conn.flush();
    }
}

struct FakeInput {
    conn: Connection,
    fi: OrgKdeKwinFakeInput,
    _queue: EventQueue<State>,
    /// The monitor's top-left corner and size in KWin's logical coordinates.
    origin: (f64, f64),
    logical: (f64, f64),
}

impl Injector for FakeInput {
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        let state = u32::from(down);
        match key {
            Key::Code(c) => self.fi.keyboard_key(c, state),
            Key::Sym(k) if self.fi.version() >= KEYSYM_SINCE => self.fi.keyboard_keysym(k, state),
            Key::Sym(k) => {
                debug!(keysym = k, "keysym input needs fake-input version 6");
                return Ok(());
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    fn pointer(&mut self, actions: &[PtrAction]) -> Result<()> {
        let axis = |a: Axis| match a {
            Axis::Vertical => wl_pointer_axis::VERTICAL,
            Axis::Horizontal => wl_pointer_axis::HORIZONTAL,
        };
        for a in actions {
            match *a {
                PtrAction::Motion {
                    x,
                    y,
                    width,
                    height,
                } => {
                    let lx =
                        self.origin.0 + f64::from(x) * self.logical.0 / f64::from(width.max(1));
                    let ly =
                        self.origin.1 + f64::from(y) * self.logical.1 / f64::from(height.max(1));
                    self.fi.pointer_motion_absolute(lx, ly);
                }
                PtrAction::Button { code, pressed } => self.fi.button(code, u32::from(pressed)),
                PtrAction::AxisDiscrete { axis: a, steps, .. } => {
                    self.fi.axis(axis(a), f64::from(steps) * WHEEL_STEP)
                }
                PtrAction::Axis { axis: a, value } => self.fi.axis(axis(a), value),
                PtrAction::AxisSource(_) | PtrAction::AxisStop(_) | PtrAction::Frame => {}
            }
        }
        self.conn.flush()?;
        Ok(())
    }
}

/// `wl_pointer.axis` values, which fake-input's `axis` takes.
mod wl_pointer_axis {
    pub const VERTICAL: u32 = 0;
    pub const HORIZONTAL: u32 = 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_file_names_the_executable_and_interfaces() {
        let t = desktop_file(std::path::Path::new("/home/u/.local/bin/ennyn-vnc"));
        assert!(
            t.contains("\nExec=/home/u/.local/bin/ennyn-vnc serve\n"),
            "{t}"
        );
        assert!(t.contains(
            "X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1,org_kde_kwin_fake_input"
        ));
        let spaced = desktop_file(std::path::Path::new("/opt/my apps/ennyn-vnc"));
        assert!(
            spaced.contains("Exec=\"/opt/my apps/ennyn-vnc\" serve"),
            "{spaced}"
        );
    }
}
