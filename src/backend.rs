//! Glue between the RFB server and the Hyprland backends: which monitor to share, and the
//! capture, input and clipboard factories for it.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tracing::info;

use crate::capture::CaptureSource;
use crate::input::{InputFactory, InputSink, KeyboardConfig, PointerConfig};
use crate::source::{CursorImage, CursorSource, Frame, FrameSource, FrameSourceFactory};

fn one() -> f64 {
    1.0
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub disabled: bool,
}

/// Hyprland's request socket. Inside the session `HYPRLAND_INSTANCE_SIGNATURE` names it; a
/// service started without that variable uses the only instance there is.
fn hyprland_socket() -> Result<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR")?);
    let hypr = runtime.join("hypr");
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        return Ok(hypr.join(sig).join(".socket.sock"));
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(&hypr)
        .with_context(|| format!("no Hyprland instance under {}", hypr.display()))?
        .filter_map(|e| Some(e.ok()?.path().join(".socket.sock")))
        .filter(|p| p.exists())
        .collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!("no Hyprland instance under {}", hypr.display()),
        n => bail!("{n} Hyprland instances are running; set HYPRLAND_INSTANCE_SIGNATURE"),
    }
}

pub fn monitors() -> Result<Vec<Monitor>> {
    let path = hyprland_socket()?;
    let mut s = UnixStream::connect(&path)
        .with_context(|| format!("connecting to Hyprland at {}", path.display()))?;
    s.write_all(b"j/monitors")?;
    let mut reply = String::new();
    s.read_to_string(&mut reply)?;
    serde_json::from_str(&reply).context("parsing Hyprland's monitor list")
}

/// The monitor to share: the configured one, else the only one, else the focused one.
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
        [] => bail!("Hyprland reports no enabled monitors"),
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

/// `CaptureSource` with its row-diff damage in RFB's rectangle form.
struct CaptureFrames(CaptureSource);

impl FrameSource for CaptureFrames {
    fn size(&self) -> (u16, u16) {
        self.0.size()
    }

    fn advance(&mut self) -> bool {
        self.0.advance()
    }

    fn frame(&self) -> &Frame {
        self.0.frame()
    }

    fn damage(&self) -> Vec<(u16, u16, u16, u16)> {
        let clamp = |v: u32| v.min(u16::MAX as u32) as u16;
        self.0
            .dirty_rects()
            .iter()
            .map(|r| (clamp(r.x), clamp(r.y), clamp(r.width), clamp(r.height)))
            .collect()
    }
}

pub fn capture_factory(output: String) -> FrameSourceFactory {
    Arc::new(move || {
        let src = CaptureSource::new(Some(&output))?;
        info!(size = ?src.size(), output = %output, "capturing");
        Ok(Box::new(CaptureFrames(src)) as Box<dyn FrameSource>)
    })
}

/// The pointer image the viewer draws at its own mouse position. Screen Sharing hides the
/// Mac's cursor over the remote picture and Hyprland does not paint its cursor into
/// captures, so without an image there is no visible pointer at all. It is always the
/// theme's arrow: the shape does not follow what the desktop would show.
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

/// Virtual keyboard and pointer bound to `output`.
pub fn input_factory(output: String, keyboard: KeyboardConfig) -> InputFactory {
    Arc::new(move |w, h| {
        let sink = crate::input::wayland::WaylandInput::connect(
            Some(&output),
            w,
            h,
            keyboard.clone(),
            PointerConfig::default(),
        )?;
        info!(output = %output, width = w, height = h, "input injection enabled");
        Ok(Box::new(sink) as Box<dyn InputSink>)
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
    fn parses_hyprland_monitor_json() {
        let json = r#"[{"id":0,"name":"DP-1","width":3440,"height":1440,"focused":false,
            "disabled":false,"scale":1.0,"extra":{"x":1}}]"#;
        let m: Vec<Monitor> = serde_json::from_str(json).unwrap();
        assert_eq!(
            m,
            [Monitor {
                name: "DP-1".into(),
                width: 3440,
                height: 1440,
                scale: 1.0,
                focused: false,
                disabled: false
            }]
        );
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
