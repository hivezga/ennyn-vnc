//! Headless outputs created for a viewer on Hyprland and Sway (`virtual_display`), removed
//! again when the viewer leaves. GNOME and KDE make theirs through their screencast APIs
//! instead (see `gnome.rs` and `kde.rs`).

use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::{Desktop, Monitor};

static NEXT: AtomicU32 = AtomicU32::new(1);
/// Hyprland output names are `ennyn-vnc-PID-N`, so leftovers of a server that died without
/// removing them can be told apart and removed.
const PREFIX: &str = "ennyn-vnc-";

/// The process that created a Hyprland virtual output, from its name.
fn owner_pid(name: &str) -> Option<u32> {
    name.strip_prefix(PREFIX)?.split_once('-')?.0.parse().ok()
}

/// Removes Hyprland virtual outputs left by servers that are no longer running (killed
/// before they could remove them). Sway's are named HEADLESS-N and cannot be told apart.
pub fn remove_stale(desktop: Desktop) {
    if desktop != Desktop::Hyprland {
        return;
    }
    let Ok(list) = super::monitors(desktop) else {
        return;
    };
    for m in list {
        let Some(pid) = owner_pid(&m.name) else {
            continue;
        };
        if pid == std::process::id() || std::path::Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        match run("hyprctl", &["output", "remove", &m.name]) {
            Ok(_) => info!(output = %m.name, "removed a virtual display left by an earlier run"),
            Err(e) => warn!("could not remove stale virtual display {}: {e:#}", m.name),
        }
    }
}

/// A headless output that exists while this lives.
pub struct VirtualOutput {
    desktop: Desktop,
    pub monitor: Monitor,
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let lower = text.to_ascii_lowercase();
    if !out.status.success() || lower.contains("error") || lower.contains("unknown request") {
        bail!(
            "{program} {}: {} {}",
            args.join(" "),
            text,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(text)
}

impl VirtualOutput {
    pub fn create(desktop: Desktop, (w, h): (u32, u32)) -> Result<Self> {
        let before: Vec<String> = super::monitors(desktop)?
            .into_iter()
            .map(|m| m.name)
            .collect();
        // Removes a created Hyprland output again on any failure until `create` succeeds.
        let mut guard = None;
        let name = match desktop {
            Desktop::Hyprland => {
                let name = format!(
                    "{PREFIX}{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                );
                run("hyprctl", &["output", "create", "headless", &name])?;
                guard = Some(Self {
                    desktop,
                    monitor: Monitor {
                        name: name.clone(),
                        ..Monitor::virtual_display(w, h)
                    },
                });
                hyprland_size(&name, w, h)?;
                Some(name)
            }
            Desktop::Sway => {
                run("swaymsg", &["create_output"])?;
                None
            }
            other => bail!("{other} has no headless outputs to create"),
        };
        // Wait for the compositor to list it.
        let deadline = Instant::now() + Duration::from_secs(3);
        let monitor = loop {
            let list = super::monitors(desktop)?;
            let found = list.into_iter().find(|m| match &name {
                Some(n) => &m.name == n,
                None => !before.contains(&m.name),
            });
            if let Some(m) = found {
                break m;
            }
            if Instant::now() > deadline {
                bail!("the new headless output did not appear");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // From here `me` removes the output when it is dropped, failures included.
        std::mem::forget(guard);
        let mut me = Self { desktop, monitor };
        if desktop == Desktop::Sway {
            run(
                "swaymsg",
                // `--` keeps swaymsg from reading --custom as its own option.
                &[
                    "--",
                    "output",
                    &me.monitor.name,
                    "mode",
                    "--custom",
                    &format!("{w}x{h}"),
                ],
            )?;
            // Pick up the new size and position.
            if let Some(m) = super::monitors(desktop)?
                .into_iter()
                .find(|m| m.name == me.monitor.name)
            {
                me.monitor = m;
            }
        }
        info!(output = %me.monitor.name, width = w, height = h, "created a virtual display");
        Ok(me)
    }
}

impl Drop for VirtualOutput {
    fn drop(&mut self) {
        let name = self.monitor.name.as_str();
        let r = match self.desktop {
            Desktop::Hyprland => run("hyprctl", &["output", "remove", name]),
            Desktop::Sway => run("swaymsg", &["output", name, "unplug"]),
            _ => Ok(String::new()),
        };
        match r {
            Ok(_) => info!(output = %name, "removed the virtual display"),
            Err(e) => warn!("could not remove virtual display {name}: {e:#}"),
        }
    }
}

/// Sets a Hyprland output's size and waits until it has it: through the Lua config API
/// (`hyprctl eval`, Hyprland 0.57 with a Lua config, where `keyword` is refused), else the
/// older `keyword monitor`.
fn hyprland_size(name: &str, w: u32, h: u32) -> Result<()> {
    let lua = format!(
        "hl.monitor({{ output = \"{name}\", mode = \"{w}x{h}@60\", position = \"auto\", scale = 1 }})"
    );
    if let Err(e) = run("hyprctl", &["eval", &lua]) {
        tracing::debug!("hyprctl eval: {e:#}; trying keyword");
        run(
            "hyprctl",
            &["keyword", "monitor", &format!("{name},{w}x{h}@60,auto,1")],
        )?;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let size = super::monitors(Desktop::Hyprland)?
            .into_iter()
            .find(|m| m.name == name)
            .map(|m| (m.width, m.height));
        if size == Some((w, h)) {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("Hyprland did not give {name} the size {w}x{h} (it has {size:?})");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Parses `virtual_display`: `WIDTHxHEIGHT`.
pub fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .trim()
        .split_once(['x', 'X'])
        .with_context(|| format!("virtual_display {s:?} is not WIDTHxHEIGHT"))?;
    let (w, h): (u32, u32) = (w.trim().parse()?, h.trim().parse()?);
    if !(320..=7680).contains(&w) || !(200..=4320).contains(&h) {
        bail!("virtual_display {s:?} is outside 320x200 to 7680x4320");
    }
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_carry_the_owner() {
        assert_eq!(owner_pid("ennyn-vnc-4242-3"), Some(4242));
        assert_eq!(owner_pid("ennyn-vnc-1"), None);
        assert_eq!(owner_pid("DP-1"), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1920x1080").unwrap(), (1920, 1080));
        assert_eq!(parse_size(" 2560X1440 ").unwrap(), (2560, 1440));
        assert!(parse_size("1920").is_err());
        assert!(parse_size("10x10").is_err());
        assert!(parse_size("axb").is_err());
    }
}
