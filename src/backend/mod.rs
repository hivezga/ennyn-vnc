//! Glue between the RFB server and the desktop: which desktop is running, which monitor to
//! share, and the capture, input and clipboard for it.
//!
//! Hyprland is reached through Wayland protocols, GNOME through Mutter's D-Bus services and
//! KDE through KWin's own Wayland protocols; see each module.

pub mod gnome;
pub mod hyprland;
pub mod kde;
pub mod pipewire;

use std::sync::Arc;

use anyhow::{Result, bail};
use serde::Deserialize;
use tracing::{info, warn};

use crate::clipboard::ClipboardBackend;
use crate::input::{InputFactory, KeyboardConfig};
use crate::source::{CursorImage, CursorSource, FrameSourceFactory};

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

/// The desktops Ennyn-vnc knows how to drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Desktop {
    Hyprland,
    Gnome,
    Kde,
}

impl std::fmt::Display for Desktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Desktop::Hyprland => "Hyprland",
            Desktop::Gnome => "GNOME",
            Desktop::Kde => "KDE Plasma",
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
    bail!(
        "no supported desktop found (Hyprland, GNOME or KDE Plasma on Wayland); \
         set `desktop` in config.toml if detection is wrong"
    )
}

pub fn monitors(desktop: Desktop) -> Result<Vec<Monitor>> {
    match desktop {
        Desktop::Hyprland => hyprland::monitors(),
        Desktop::Gnome => gnome::monitors(),
        Desktop::Kde => kde::monitors(),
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
            info!(
                output = %pick.name,
                "several monitors ({}); sharing the focused one. Set `output` in config.toml to choose",
                names()
            );
            Ok(pick.name.clone())
        }
    }
}

/// Everything the RFB server needs from the desktop.
pub struct Backend {
    pub frame_source: FrameSourceFactory,
    pub input: Option<InputFactory>,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
}

/// Connects to `desktop` for sharing `monitor`.
pub fn open(
    desktop: Desktop,
    monitor: &Monitor,
    keyboard: KeyboardConfig,
    input: bool,
    clipboard: bool,
) -> Result<Backend> {
    let output = monitor.name.clone();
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
    Ok(match desktop {
        Desktop::Hyprland => Backend {
            frame_source: hyprland::capture_factory(output.clone()),
            input: input.then(|| hyprland::input_factory(output, keyboard)),
            clipboard: wayland_clipboard(clipboard),
        },
        Desktop::Gnome => {
            let g = gnome::Gnome::start(clipboard)?;
            let frames = g.clone();
            let inp = g.clone();
            Backend {
                frame_source: Arc::new(move || frames.frames(&output)),
                input: input.then(|| -> InputFactory {
                    Arc::new(move |w, h| inp.input(keyboard.clone(), w, h))
                }),
                clipboard: clipboard.then(|| Arc::new(g) as Arc<dyn ClipboardBackend>),
            }
        }
        Desktop::Kde => {
            kde::register()?;
            let kde = kde::Kde::new(monitor.clone());
            let frames = kde.clone();
            Backend {
                frame_source: Arc::new(move || frames.frames()),
                input: input.then(|| -> InputFactory {
                    Arc::new(move |w, h| kde.input(keyboard.clone(), w, h))
                }),
                clipboard: wayland_clipboard(clipboard),
            }
        }
    })
}

/// The pointer image the viewer draws at its own mouse position. Screen Sharing hides the
/// Mac's cursor over the remote picture and the capture leaves the cursor out, so without
/// an image there is no visible pointer at all. It is always the theme's arrow: the shape
/// does not follow what the desktop would show.
struct PointerImage(CursorImage);

impl CursorSource for PointerImage {
    fn image(&self) -> Option<&CursorImage> {
        Some(&self.0)
    }

    fn position(&self) -> Option<(u16, u16)> {
        None
    }
}

/// The cursor theme's arrow at the monitor's scale, or a plain built-in arrow when no
/// theme can be read (for example a server started without the session's XCURSOR_THEME).
pub fn cursor_factory(scale: f64) -> crate::source::CursorSourceFactory {
    let themed = match crate::cursor::default_pointer(scale) {
        Ok(img) => Some(img),
        Err(e) => {
            info!("cursor theme unavailable, using the built-in arrow: {e:#}");
            None
        }
    };
    Arc::new(move || match &themed {
        Some(img) => Box::new(PointerImage(img.clone())) as Box<dyn CursorSource>,
        None => Box::new(crate::source::TestCursor::default()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(from_current_desktop("sway"), None);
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
