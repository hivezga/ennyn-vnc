// From wayshare (https://github.com/wesleygrimes/wayshare) at commit 257791a4, Apache-2.0.
// See NOTICE. Changes for Ennyn-vnc, if any, are listed below this line.
// Ennyn-vnc: removed the hyprland and exclusive modules and connect_wayland (replaced by a version that needs no Hyprland socket).

//! Output sizing so the shared desktop matches the client's window and Retina scale.

pub mod apple;

use anyhow::Result;

/// Connects to the compositor named by `$WAYLAND_DISPLAY`. A server started outside the
/// desktop session (over SSH, or by a service manager without the variable) has none, so
/// it falls back to the session's socket in `$XDG_RUNTIME_DIR` when there is exactly one.
pub fn connect_wayland() -> Result<wayland_client::Connection> {
    use anyhow::Context;
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return wayland_client::Connection::connect_to_env().context("connecting to Wayland");
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context(
        "neither WAYLAND_DISPLAY nor XDG_RUNTIME_DIR is set; cannot find the desktop session",
    )?;
    let path = sole_wayland_socket(std::path::Path::new(&runtime))?;
    let stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("connecting to {}", path.display()))?;
    Ok(wayland_client::Connection::from_socket(stream)?)
}

/// The one `wayland-N` socket in `dir`.
fn sole_wayland_socket(dir: &std::path::Path) -> Result<std::path::PathBuf> {
    use anyhow::Context;
    use std::os::unix::fs::FileTypeExt;
    let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| {
                n.strip_prefix("wayland-")
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            }) && e.file_type().is_ok_and(|t| t.is_socket())
        })
        .map(|e| e.path())
        .collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => anyhow::bail!(
            "WAYLAND_DISPLAY is not set and no Wayland session was found in {}",
            dir.display()
        ),
        n => anyhow::bail!(
            "WAYLAND_DISPLAY is not set and {n} Wayland sessions are running; set it to choose one"
        ),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub scale: f64,
    pub x: i32,
    pub y: i32,
    pub focused: bool,
    pub disabled: bool,
    pub transform: u32,
    pub active_workspace: Option<i64>,
}

impl OutputInfo {
    pub fn mode(&self) -> DisplayMode {
        DisplayMode {
            width: self.width,
            height: self.height,
            refresh_hz: self.refresh_hz,
            scale: self.scale,
        }
    }
}

pub trait DisplayManager: Send {
    fn outputs(&mut self) -> Result<Vec<OutputInfo>>;
    /// Applies `mode` (pixel size) to `output` and returns what the compositor actually set.
    fn set_mode(&mut self, output: &str, mode: &DisplayMode) -> Result<OutputInfo>;
    fn create_headless(&mut self, name: &str) -> Result<()>;
    fn remove_output(&mut self, name: &str) -> Result<()>;
}

/// Rounds a requested pixel size down so `size / scale` is a whole number of logical pixels;
/// compositors reject (Hyprland silently replaces) scales that don't divide the mode.
/// `scale` is snapped to 1/120 steps (wp-fractional-scale).
pub fn fit_mode(width: u32, height: u32, refresh_hz: f64, scale: f64) -> DisplayMode {
    let n = ((scale * 120.0).round() as u32).max(1);
    let step = n / gcd(n, 120);
    let fit = |v: u32| (v / step * step).max(step);
    DisplayMode {
        width: fit(width),
        height: fit(height),
        refresh_hz,
        scale: n as f64 / 120.0,
    }
}

/// A pixel size and refresh rate a physical monitor advertises (from its EDID).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdvertisedMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
}

/// Picks the mode to set on a physical monitor for `requested`, or `None` to leave it alone.
///
/// Custom modes can make a real panel lose sync and drop off the link, which ends capture.
/// Only sizes the monitor advertises are used, at the advertised refresh closest to the
/// request; otherwise the viewer scales the current mode instead.
pub fn physical_mode(
    requested: &DisplayMode,
    advertised: &[AdvertisedMode],
) -> Option<DisplayMode> {
    let best = advertised
        .iter()
        .filter(|m| m.width == requested.width && m.height == requested.height)
        .min_by(|a, b| {
            let d = |m: &AdvertisedMode| (m.refresh_hz - requested.refresh_hz).abs();
            d(a).total_cmp(&d(b))
        })?;
    Some(DisplayMode {
        refresh_hz: best.refresh_hz,
        ..requested.clone()
    })
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_only_wayland_socket() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("ennyn-wl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(sole_wayland_socket(&dir).is_err());
        // Lock files and unrelated sockets sit beside the real one.
        std::fs::write(dir.join("wayland-1.lock"), b"").unwrap();
        std::fs::write(dir.join("wayland-9"), b"not a socket").unwrap();
        let _other = UnixListener::bind(dir.join("pipewire-0")).unwrap();
        let _a = UnixListener::bind(dir.join("wayland-1")).unwrap();
        assert_eq!(sole_wayland_socket(&dir).unwrap(), dir.join("wayland-1"));
        let _b = UnixListener::bind(dir.join("wayland-2")).unwrap();
        assert!(sole_wayland_socket(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fit_mode_rounds_to_scale() {
        assert_eq!(
            fit_mode(3456, 2160, 60.0, 2.0),
            DisplayMode {
                width: 3456,
                height: 2160,
                refresh_hz: 60.0,
                scale: 2.0
            }
        );
        let m = fit_mode(2001, 1333, 60.0, 2.0);
        assert_eq!((m.width, m.height), (2000, 1332));
        let m = fit_mode(2001, 1333, 60.0, 1.5);
        assert_eq!((m.width, m.height), (2001, 1332));
        let m = fit_mode(1001, 999, 60.0, 1.25);
        assert_eq!((m.width, m.height), (1000, 995));
        let m = fit_mode(1001, 999, 60.0, 1.0);
        assert_eq!((m.width, m.height, m.scale), (1001, 999, 1.0));
        assert_eq!(fit_mode(1000, 1000, 60.0, 1.7).scale, 1.7);
    }

    #[test]
    fn physical_mode_uses_only_advertised_sizes() {
        let adv = |width, height, refresh_hz| AdvertisedMode {
            width,
            height,
            refresh_hz,
        };
        let modes = [
            adv(1920, 1080, 60.0),
            adv(1920, 1080, 59.94),
            adv(1920, 1080, 50.0),
            adv(1280, 720, 60.0),
        ];
        let req = |width, height, refresh_hz| DisplayMode {
            width,
            height,
            refresh_hz,
            scale: 2.0,
        };
        // Sizes the Mac sent while its window was dragged; the panel lists none of them.
        assert_eq!(physical_mode(&req(2780, 1842, 60.0), &modes), None);
        assert_eq!(physical_mode(&req(3840, 2160, 60.0), &modes), None);
        assert_eq!(physical_mode(&req(1920, 1080, 60.0), &[]), None);
        // An advertised size keeps the requested scale and snaps to the closest refresh.
        assert_eq!(
            physical_mode(&req(1920, 1080, 59.9), &modes),
            Some(req(1920, 1080, 59.94))
        );
        assert_eq!(
            physical_mode(&req(1280, 720, 30.0), &modes),
            Some(req(1280, 720, 60.0))
        );
    }
}
