//! Glue between the RFB server and the desktop: which desktop is running, which monitor to
//! share, and the capture, input and clipboard for it.
//!
//! Hyprland is reached through Wayland protocols, GNOME through Mutter's D-Bus services and
//! KDE through KWin's own Wayland protocols; see each module.

pub mod ext_cursor;
pub mod gnome;
pub mod hyprland;
pub mod kde;
pub mod pipewire;
pub mod virtual_output;
pub mod wlroots;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::clipboard::ClipboardBackend;
use crate::input::{InputFactory, KeyboardConfig};
use crate::source::{CursorImage, CursorSource, CursorSourceFactory, FrameSourceFactory};

fn one() -> f64 {
    1.0
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Position in the desktop's logical layout.
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub disabled: bool,
}

impl Monitor {
    /// A display that exists only for viewers, at the layout's origin until the compositor
    /// says where it put it.
    pub fn virtual_display(width: u32, height: u32) -> Self {
        Self {
            name: "virtual".into(),
            width,
            height,
            x: 0,
            y: 0,
            scale: 1.0,
            focused: false,
            disabled: false,
        }
    }
}

/// The desktops Ennyn-vnc knows how to drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Desktop {
    Hyprland,
    Gnome,
    Kde,
    Sway,
    Niri,
}

impl std::fmt::Display for Desktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Desktop::Hyprland => "Hyprland",
            Desktop::Gnome => "GNOME",
            Desktop::Kde => "KDE Plasma",
            Desktop::Sway => "Sway",
            Desktop::Niri => "niri",
        })
    }
}

/// The desktop named in `XDG_CURRENT_DESKTOP`, a colon-separated list such as
/// `ubuntu:GNOME`.
fn from_current_desktop(value: &str) -> Option<Desktop> {
    value
        .split(':')
        .find_map(|d| match d.to_ascii_lowercase().as_str() {
            "hyprland" => Some(Desktop::Hyprland),
            "gnome" => Some(Desktop::Gnome),
            "kde" => Some(Desktop::Kde),
            "sway" => Some(Desktop::Sway),
            "niri" => Some(Desktop::Niri),
            _ => None,
        })
}

/// The configured desktop, else `XDG_CURRENT_DESKTOP`, else whichever compositor answers.
/// A service started outside the session may lack the variable, so the probes matter.
pub fn detect(configured: Option<Desktop>) -> Result<Desktop> {
    if let Some(d) = configured {
        return Ok(d);
    }
    if let Some(d) = std::env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .and_then(|v| from_current_desktop(&v))
    {
        return Ok(d);
    }
    if hyprland::available() {
        return Ok(Desktop::Hyprland);
    }
    if gnome::available() {
        return Ok(Desktop::Gnome);
    }
    if kde::available() {
        return Ok(Desktop::Kde);
    }
    if wlroots::sway_available() {
        return Ok(Desktop::Sway);
    }
    if wlroots::niri_available() {
        return Ok(Desktop::Niri);
    }
    bail!(
        "no supported desktop found (Hyprland, GNOME, KDE Plasma, Sway or niri on Wayland); \
         set `desktop` in config.toml if detection is wrong"
    )
}

pub fn monitors(desktop: Desktop) -> Result<Vec<Monitor>> {
    match desktop {
        Desktop::Hyprland => hyprland::monitors(),
        Desktop::Gnome => gnome::monitors(),
        Desktop::Kde => kde::monitors(),
        Desktop::Sway => wlroots::sway_monitors(),
        Desktop::Niri => wlroots::niri_monitors(),
    }
}

/// The monitor to share: the configured one, else the only one, else the focused one
/// (GNOME: the primary one).
pub fn pick_output(configured: Option<&str>, monitors: &[Monitor]) -> Result<String> {
    let enabled: Vec<&Monitor> = monitors.iter().filter(|m| !m.disabled).collect();
    let names = || {
        let n: Vec<&str> = enabled.iter().map(|m| m.name.as_str()).collect();
        n.join(", ")
    };
    if let Some(want) = configured {
        if enabled.iter().any(|m| m.name == want) {
            return Ok(want.to_string());
        }
        bail!(
            "output {want:?} is not an enabled monitor (have: {})",
            names()
        );
    }
    match enabled.as_slice() {
        [] => bail!("the desktop reports no enabled monitors"),
        [only] => Ok(only.name.clone()),
        many => {
            let pick = many.iter().find(|m| m.focused).unwrap_or(&many[0]);
            debug!(output = %pick.name, "several monitors ({}); the focused one", names());
            Ok(pick.name.clone())
        }
    }
}

/// Everything the RFB server needs from the desktop.
pub struct Backend {
    pub frame_source: FrameSourceFactory,
    pub input: Option<InputFactory>,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    /// The pointer image for each session: the desktop's real cursor where it can be had,
    /// else the theme's arrow.
    pub cursor: CursorSourceFactory,
}

/// Which monitor sessions share: a configured name or, with none, the only or focused one
/// at the moment a session starts. Changing it makes running sessions switch on their next
/// frame (see `generation`).
pub struct Selection {
    desktop: Desktop,
    wanted: Mutex<Option<String>>,
    generation: Arc<AtomicU64>,
    /// What the newest capture resolved to; its input follows it.
    resolved: Mutex<Option<Monitor>>,
    /// Viewers get a virtual display of this size instead of a monitor.
    virtual_size: Option<(u32, u32)>,
}

impl Selection {
    pub fn new(
        desktop: Desktop,
        wanted: Option<String>,
        virtual_size: Option<(u32, u32)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            desktop,
            wanted: Mutex::new(wanted),
            generation: Arc::default(),
            resolved: Mutex::new(None),
            virtual_size,
        })
    }

    pub fn virtual_size(&self) -> Option<(u32, u32)> {
        self.virtual_size
    }

    /// Records the monitor a capture actually uses (a virtual display made for it).
    pub fn set_resolved(&self, m: Monitor) {
        *self.resolved.lock().unwrap() = Some(m);
    }

    pub fn desktop(&self) -> Desktop {
        self.desktop
    }

    /// The configured monitor name, or `None` for "the focused one".
    pub fn wanted(&self) -> Option<String> {
        self.wanted.lock().unwrap().clone()
    }

    /// Bumped by every `set`; sessions compare it with the value they started with.
    pub fn generation(&self) -> Arc<AtomicU64> {
        self.generation.clone()
    }

    /// Changes the monitor for new and running sessions. Returns the monitor it resolves to
    /// now; an unknown name is refused and changes nothing.
    pub fn set(&self, wanted: Option<String>) -> Result<Monitor> {
        if self.virtual_size.is_some() {
            bail!(
                "viewers get virtual displays (`virtual_display`), so there is no monitor to switch"
            );
        }
        let list = monitors(self.desktop)?;
        let name = pick_output(wanted.as_deref(), &list)?;
        let m = list
            .into_iter()
            .find(|m| m.name == name)
            .expect("picked from the list");
        {
            let mut current = self.wanted.lock().unwrap();
            // The same named monitor: running sessions keep their capture. `auto` again
            // still moves them to the monitor focused now.
            if wanted.is_some() && *current == wanted {
                return Ok(m);
            }
            *current = wanted;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        info!(output = %m.name, "switching the shared monitor");
        Ok(m)
    }

    /// The monitor a capture starting now should share; remembered for its input. With a
    /// virtual display this is only its placeholder; the backend creating it records the
    /// real one with `set_resolved`.
    pub fn resolve(&self) -> Result<Monitor> {
        if let Some((w, h)) = self.virtual_size {
            let m = Monitor::virtual_display(w, h);
            *self.resolved.lock().unwrap() = Some(m.clone());
            return Ok(m);
        }
        let list = monitors(self.desktop)?;
        let name = pick_output(self.wanted().as_deref(), &list)?;
        let m = list
            .into_iter()
            .find(|m| m.name == name)
            .expect("picked from the list");
        *self.resolved.lock().unwrap() = Some(m.clone());
        Ok(m)
    }

    /// The monitor of the newest capture.
    pub fn resolved(&self) -> Result<Monitor> {
        let known = self.resolved.lock().unwrap().clone();
        match known {
            Some(m) => Ok(m),
            None => self.resolve(),
        }
    }
}

/// Connects to the desktop of `selection`.
pub fn open(
    selection: Arc<Selection>,
    keyboard: KeyboardConfig,
    input: bool,
    clipboard: bool,
) -> Result<Backend> {
    let desktop = selection.desktop();
    // Fails early when the configured monitor does not exist.
    selection.resolve()?;
    if selection.virtual_size().is_some() {
        virtual_output::remove_stale(desktop);
    }
    let wayland_clipboard = |on: bool| -> Option<Arc<dyn ClipboardBackend>> {
        if !on {
            return None;
        }
        match crate::clipboard::wayland::WaylandClipboard::spawn() {
            Ok(cb) => Some(Arc::new(cb)),
            Err(e) => {
                warn!("clipboard sharing is off: {e:#}");
                None
            }
        }
    };
    let fallback = theme_arrows(selection.clone());
    Ok(match desktop {
        Desktop::Hyprland | Desktop::Sway | Desktop::Niri => Backend {
            frame_source: hyprland::capture_factory(selection.clone()),
            cursor: ext_cursor_factory(selection.clone(), fallback),
            input: input.then(|| hyprland::input_factory(selection, keyboard)),
            clipboard: wayland_clipboard(clipboard),
        },
        Desktop::Gnome => {
            let g = gnome::Gnome::start(clipboard)?;
            let frames = g.clone();
            let inp = g.clone();
            let cell = Arc::new(CursorCell::default());
            let stream_cell = cell.clone();
            Backend {
                frame_source: Arc::new(move || {
                    let m = selection.resolve()?;
                    match selection.virtual_size() {
                        Some(size) => frames.frames("", stream_cell.clone(), Some(size)),
                        None => frames.frames(&m.name, stream_cell.clone(), None),
                    }
                }),
                cursor: live_cursor_factory(cell, fallback),
                input: input.then(|| -> InputFactory {
                    Arc::new(move |w, h| inp.input(keyboard.clone(), w, h))
                }),
                clipboard: clipboard.then(|| Arc::new(g) as Arc<dyn ClipboardBackend>),
            }
        }
        Desktop::Kde => {
            kde::register()?;
            let kde = kde::Kde::new(selection);
            let frames = kde.clone();
            let cell = Arc::new(CursorCell::default());
            let stream_cell = cell.clone();
            Backend {
                frame_source: Arc::new(move || frames.frames(stream_cell.clone())),
                cursor: live_cursor_factory(cell, fallback),
                input: input.then(|| -> InputFactory {
                    Arc::new(move |w, h| kde.input(keyboard.clone(), w, h))
                }),
                clipboard: wayland_clipboard(clipboard),
            }
        }
    })
}

/// A frame source that keeps something alive with it (a virtual display).
pub struct Guarded {
    pub inner: Box<dyn crate::source::FrameSource>,
    pub _guard: Box<dyn Send>,
}

impl crate::source::FrameSource for Guarded {
    fn size(&self) -> (u16, u16) {
        self.inner.size()
    }
    fn advance(&mut self) -> bool {
        self.inner.advance()
    }
    fn frame(&self) -> &crate::source::Frame {
        self.inner.frame()
    }
    fn damage(&self) -> Vec<(u16, u16, u16, u16)> {
        self.inner.damage()
    }
    fn ended(&self) -> Option<String> {
        self.inner.ended()
    }
}

/// The newest cursor image a desktop reported. A capture thread publishes into it; each
/// session's [`LiveCursor`] picks it up.
#[derive(Default)]
pub struct CursorCell {
    latest: Mutex<Option<CursorImage>>,
}

/// Above the serials of theme cursors, which start at 1.
static NEXT_CURSOR_SERIAL: AtomicU64 = AtomicU64::new(1 << 32);

impl CursorCell {
    /// Stores `img` under a new serial, unless it is the image already stored.
    pub fn publish(&self, mut img: CursorImage) {
        let mut latest = self.latest.lock().unwrap();
        if let Some(old) = latest.as_ref()
            && (old.width, old.height, old.hotspot) == (img.width, img.height, img.hotspot)
            && old.pixels == img.pixels
        {
            return;
        }
        img.serial = NEXT_CURSOR_SERIAL.fetch_add(1, Ordering::Relaxed);
        debug!(
            w = img.width,
            h = img.height,
            hotspot = ?img.hotspot,
            "cursor shape changed"
        );
        *latest = Some(img);
    }

    fn newer_than(&self, serial: u64) -> Option<CursorImage> {
        self.latest
            .lock()
            .unwrap()
            .as_ref()
            .filter(|i| i.serial != serial)
            .cloned()
    }
}

/// The pointer image the viewer draws at its own mouse position. Screen Sharing hides the
/// Mac's cursor over the remote picture and the capture leaves the cursor out, so without
/// an image there is no visible pointer at all. Shows `fallback` (the theme's arrow) until
/// the desktop reports its real cursor.
pub struct LiveCursor {
    cell: Arc<CursorCell>,
    current: CursorImage,
    /// Keeps a per-session capture running (Hyprland's cursor session).
    _keep: Option<Box<dyn Send + Sync>>,
}

impl CursorSource for LiveCursor {
    fn poll(&mut self) {
        if let Some(img) = self.cell.newer_than(self.current.serial) {
            self.current = img;
        }
    }

    fn image(&self) -> Option<&CursorImage> {
        Some(&self.current)
    }

    fn position(&self) -> Option<(u16, u16)> {
        None
    }
}

/// The cursor theme's arrow at the monitor's scale, or a plain built-in arrow when no
/// theme can be read (for example a server started without the session's XCURSOR_THEME).
fn theme_pointer(scale: f64) -> CursorImage {
    match crate::cursor::default_pointer(scale) {
        Ok(img) => img,
        Err(e) => {
            info!("cursor theme unavailable, using the built-in arrow: {e:#}");
            crate::source::TestCursor::default()
                .image()
                .expect("the test cursor has an image")
                .clone()
        }
    }
}

/// The pointer a new session starts with.
type Fallback = Arc<dyn Fn() -> CursorImage + Send + Sync>;

/// The theme's arrow at the scale of the monitor the session's capture resolved to (it
/// changes with `ennyn-vnc output`), read from the theme once per scale.
fn theme_arrows(selection: Arc<Selection>) -> Fallback {
    let cache: Mutex<std::collections::HashMap<u64, CursorImage>> = Mutex::default();
    Arc::new(move || {
        let scale = selection.resolved().map_or(1.0, |m| m.scale);
        cache
            .lock()
            .unwrap()
            .entry(scale.to_bits())
            .or_insert_with(|| theme_pointer(scale))
            .clone()
    })
}

/// Sessions follow `cell`, which the desktop's stream keeps up to date.
fn live_cursor_factory(cell: Arc<CursorCell>, fallback: Fallback) -> CursorSourceFactory {
    Arc::new(move || {
        Box::new(LiveCursor {
            cell: cell.clone(),
            current: fallback(),
            _keep: None,
        }) as Box<dyn CursorSource>
    })
}

/// Each session opens its own cursor session on its monitor; without one, the theme's arrow.
fn ext_cursor_factory(selection: Arc<Selection>, fallback: Fallback) -> CursorSourceFactory {
    static TOLD: AtomicBool = AtomicBool::new(false);
    Arc::new(move || {
        let cell = Arc::new(CursorCell::default());
        let started = selection
            .resolved()
            .and_then(|m| ext_cursor::start(&m.name, cell.clone()));
        let keep = match started {
            Ok(guard) => Some(Box::new(guard) as Box<dyn Send + Sync>),
            Err(e) => {
                if !TOLD.swap(true, Ordering::Relaxed) {
                    info!("showing the theme's arrow only: {e:#}");
                }
                None
            }
        };
        Box::new(LiveCursor {
            cell,
            current: fallback(),
            _keep: keep,
        }) as Box<dyn CursorSource>
    })
}

/// Wayland and PipeWire cursor bitmaps carry premultiplied alpha; CursorImage wants it
/// straight. Takes and returns `0xAARRGGBB`.
pub fn unpremultiply(argb: u32) -> u32 {
    let a = argb >> 24;
    if a == 0 {
        return 0;
    }
    if a == 255 {
        return argb;
    }
    let c = |shift: u32| (((argb >> shift) & 0xff) * 255 / a).min(255) << shift;
    (a << 24) | c(16) | c(8) | c(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpremultiplies_alpha() {
        assert_eq!(unpremultiply(0x0000_0000), 0);
        assert_eq!(unpremultiply(0xff12_3456), 0xff12_3456);
        assert_eq!(unpremultiply(0x8040_2000), 0x807f_3f00);
        // Bad input (colour above alpha) saturates instead of overflowing.
        assert_eq!(unpremultiply(0x10ff_ffff), 0x10ff_ffff);
    }

    fn img(px: u32) -> CursorImage {
        CursorImage {
            serial: 0,
            width: 1,
            height: 1,
            hotspot: (0, 0),
            pixels: vec![px],
        }
    }

    #[test]
    fn live_cursor_follows_the_cell_and_skips_repeats() {
        let cell = Arc::new(CursorCell::default());
        let mut first = img(1);
        first.serial = 1;
        let fallback: Fallback = Arc::new(move || first.clone());
        let mut c = live_cursor_factory(cell.clone(), fallback)();
        c.poll();
        assert_eq!(c.image().unwrap().pixels, [1]);
        cell.publish(img(2));
        c.poll();
        let first = c.image().unwrap().serial;
        assert_eq!(c.image().unwrap().pixels, [2]);
        cell.publish(img(2));
        c.poll();
        assert_eq!(c.image().unwrap().serial, first, "same image, same serial");
        cell.publish(img(3));
        c.poll();
        assert_eq!(c.image().unwrap().pixels, [3]);
        assert!(c.image().unwrap().serial > first);
    }

    fn mon(name: &str, focused: bool, disabled: bool) -> Monitor {
        Monitor {
            name: name.into(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            scale: 1.0,
            focused,
            disabled,
        }
    }

    #[test]
    fn picks_configured_then_only_then_focused() {
        let two = [mon("DP-1", false, false), mon("DP-3", true, false)];
        assert_eq!(pick_output(Some("DP-1"), &two).unwrap(), "DP-1");
        assert_eq!(pick_output(None, &two).unwrap(), "DP-3");
        assert_eq!(pick_output(None, &two[..1]).unwrap(), "DP-1");
        let err = pick_output(Some("HDMI-A-1"), &two).unwrap_err().to_string();
        assert!(err.contains("DP-1, DP-3"), "{err}");
        assert!(pick_output(None, &[mon("DP-1", true, true)]).is_err());
    }

    #[test]
    fn current_desktop_names() {
        assert_eq!(from_current_desktop("ubuntu:GNOME"), Some(Desktop::Gnome));
        assert_eq!(from_current_desktop("KDE"), Some(Desktop::Kde));
        assert_eq!(from_current_desktop("Hyprland"), Some(Desktop::Hyprland));
        assert_eq!(from_current_desktop("sway"), Some(Desktop::Sway));
        assert_eq!(from_current_desktop("niri"), Some(Desktop::Niri));
        assert_eq!(from_current_desktop("weston"), None);
        assert_eq!(from_current_desktop(""), None);
    }
    /// The Mac in the findings uses the Latin American layout; the keymap built for it
    /// must be one xkbcommon accepts.
    #[test]
    fn latam_keymap_compiles() {
        let cfg = KeyboardConfig {
            layout: "latam".into(),
            ..KeyboardConfig::default()
        };
        let text = crate::input::keyboard::keymap_text(&cfg, &[]);
        let path = std::env::temp_dir().join(format!("ennyn-keymap-{}.xkb", std::process::id()));
        std::fs::write(&path, &text).unwrap();
        let out = std::process::Command::new("xkbcli")
            .args(["compile-keymap", "--keymap"])
            .arg(&path)
            .output();
        std::fs::remove_file(&path).unwrap();
        let Ok(out) = out else {
            eprintln!("xkbcli not installed; skipping");
            return;
        };
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let compiled = String::from_utf8_lossy(&out.stdout);
        assert!(compiled.contains("ntilde"), "no ñ in the compiled keymap");
        assert!(
            compiled.contains("dead_acute"),
            "no dead acute in the compiled keymap"
        );
    }
}
