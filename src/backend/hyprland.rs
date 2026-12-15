//! Hyprland: monitors from its request socket, capture through ext-image-copy-capture,
//! input through the wlr virtual pointer and virtual keyboard.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use tracing::info;

use super::Monitor;
use crate::capture::CaptureSource;
use crate::input::{InputFactory, InputSink, KeyboardConfig, PointerConfig};
use crate::source::{Frame, FrameSource, FrameSourceFactory};

/// Is a Hyprland instance running for this user?
pub fn available() -> bool {
    hyprland_socket().is_ok()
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

pub fn capture_factory(selection: Arc<super::Selection>) -> FrameSourceFactory {
    Arc::new(move || {
        if let Some(size) = selection.virtual_size() {
            let vout = super::virtual_output::VirtualOutput::create(selection.desktop(), size)?;
            selection.set_resolved(vout.monitor.clone());
            let src = CaptureSource::new(Some(&vout.monitor.name))?;
            let name = vout.monitor.name.clone();
            info!(size = ?src.size(), output = %name, "capturing a virtual display");
            return Ok(Box::new(super::Guarded {
                inner: Box::new(CaptureFrames(src)),
                _guard: Box::new(vout),
            }) as Box<dyn FrameSource>);
        }
        let output = selection.resolve()?.name;
        let src = CaptureSource::new(Some(&output))?;
        info!(size = ?src.size(), output = %output, "capturing");
        Ok(Box::new(CaptureFrames(src)) as Box<dyn FrameSource>)
    })
}

/// Virtual keyboard and pointer bound to the monitor of the newest capture.
pub fn input_factory(selection: Arc<super::Selection>, keyboard: KeyboardConfig) -> InputFactory {
    Arc::new(move |w, h| {
        let output = selection.resolved()?.name;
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

    #[test]
    fn parses_hyprland_monitor_json() {
        let json = r#"[{"id":0,"name":"DP-1","width":3440,"height":1440,"focused":false,
            "disabled":false,"scale":1.0,"x":0,"y":0,"extra":{"x":1}}]"#;
        let m: Vec<Monitor> = serde_json::from_str(json).unwrap();
        assert_eq!(
            m,
            [Monitor {
                name: "DP-1".into(),
                width: 3440,
                height: 1440,
                x: 0,
                y: 0,
                scale: 1.0,
                focused: false,
                disabled: false
            }]
        );
    }
}
