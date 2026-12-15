//! Reaching the machine after a reboot without someone at the desk. A true login-screen
//! server would have to hook into each display manager's greeter as root; instead the
//! display manager logs the user in by itself, the server locks the session as soon as it
//! starts (`lock_on_start`), and the viewer unlocks it by typing the password through
//! Screen Sharing. GNOME cannot do this: it stops screen sharing while locked.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use crate::backend::Desktop;

/// Locks this user's graphical session once per boot (the mark lives in the runtime
/// directory, which a reboot or logout clears), so service restarts do not lock again.
pub fn lock_once(desktop: Desktop) -> Result<()> {
    if desktop == Desktop::Gnome {
        bail!(
            "lock_on_start does nothing on GNOME: GNOME stops screen sharing while the screen \
             is locked, so a locked session could not be reached"
        );
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let mark = PathBuf::from(runtime)
        .join("ennyn-vnc")
        .join("locked-on-start");
    if mark.exists() {
        return Ok(());
    }
    let id = graphical_session()?;
    let st = Command::new("loginctl")
        .args(["lock-session", &id])
        .status()
        .context("running loginctl")?;
    if !st.success() {
        bail!("loginctl lock-session {id} failed");
    }
    if let Some(d) = mark.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&mark, b"")?;
    info!(session = %id, "locked the session at start; unlock it by typing the password from the Mac");
    // A locker sets LockedHint; with none listening (Hyprland without hypridle, Sway without
    // swayidle) nothing locked.
    std::thread::sleep(Duration::from_secs(3));
    if !locked_hint(&id) {
        warn!(
            "nothing locked the screen: the desktop needs a locker that answers logind's lock \
             request (on Hyprland, hypridle with lock_cmd = hyprlock; on Sway, swayidle with \
             `lock 'swaylock'`)"
        );
    }
    Ok(())
}

/// The id of this user's session on the screen: logind's "display" session.
fn graphical_session() -> Result<String> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let out = Command::new("loginctl")
        .args(["show-user", &uid.to_string(), "-p", "Display", "--value"])
        .output()
        .context("running loginctl")?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if id.is_empty() {
        bail!("logind knows no graphical session of this user");
    }
    Ok(id)
}

fn locked_hint(id: &str) -> bool {
    Command::new("loginctl")
        .args(["show-session", id, "-p", "LockedHint", "--value"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
}

/// The display manager systemd starts, from `display-manager.service`.
pub fn display_manager() -> Option<String> {
    let link = std::fs::read_link("/etc/systemd/system/display-manager.service").ok()?;
    let name = link.file_stem()?.to_string_lossy().to_string();
    Some(name)
}

/// What to do so the user is logged in after a reboot without typing at the machine.
/// Nothing here is run: it changes system files and needs root.
pub fn autologin_hints(dm: Option<&str>, user: &str, desktop: Option<Desktop>) -> Vec<String> {
    let session = match desktop {
        Some(Desktop::Kde) => "plasma",
        Some(Desktop::Hyprland) => "hyprland",
        Some(Desktop::Sway) => "sway",
        Some(Desktop::Niri) => "niri",
        Some(Desktop::Gnome) | None => "gnome",
    };
    let command = match desktop {
        Some(Desktop::Hyprland) => "Hyprland",
        Some(Desktop::Sway) => "sway",
        Some(Desktop::Niri) => "niri-session",
        _ => "startplasma-wayland",
    };
    let mut v = Vec::new();
    if desktop == Some(Desktop::Gnome) {
        v.push(
            "GNOME stops screen sharing while locked, so after a reboot it is only reachable \
             with automatic login and no lock at all. Think twice before doing that."
                .into(),
        );
    }
    match dm {
        Some("sddm") => {
            v.push("SDDM logs you in at boot with:".into());
            v.push(format!(
                "printf '[Autologin]\\nUser={user}\\nSession={session}\\n' | sudo tee /etc/sddm.conf.d/ennyn-autologin.conf"
            ));
        }
        Some("gdm" | "gdm3") => {
            let file = if dm == Some("gdm3") {
                "/etc/gdm3/custom.conf"
            } else {
                "/etc/gdm/custom.conf"
            };
            v.push(format!(
                "GDM logs you in at boot with, under [daemon] in {file}:"
            ));
            v.push("AutomaticLoginEnable=True".into());
            v.push(format!("AutomaticLogin={user}"));
        }
        Some("greetd") => {
            v.push("greetd logs you in at boot with, in /etc/greetd/config.toml:".into());
            v.push("[initial_session]".into());
            v.push(format!("command = \"{command}\""));
            v.push(format!("user = \"{user}\""));
        }
        Some("lightdm") => {
            v.push("LightDM logs you in at boot with:".into());
            v.push(format!(
                "printf '[Seat:*]\\nautologin-user={user}\\nautologin-session={session}\\n' | sudo tee /etc/lightdm/lightdm.conf.d/ennyn-autologin.conf"
            ));
        }
        other => v.push(format!(
            "Set up automatic login for {user} in your display manager ({}).",
            other.unwrap_or("none found")
        )),
    }
    if desktop != Some(Desktop::Gnome) {
        v.push(
            "Then set lock_on_start = true, so the session locks itself until you unlock it \
             from the Mac."
                .into(),
        );
    }
    v
}

/// Whether `path` is the user's own config dir (setup only offers this for the real one).
pub fn is_default_config(dir: &Path) -> bool {
    crate::config::config_dir().is_ok_and(|d| d == dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_per_display_manager() {
        let sddm = autologin_hints(Some("sddm"), "ana", Some(Desktop::Kde)).join("\n");
        assert!(
            sddm.contains("User=ana") && sddm.contains("Session=plasma"),
            "{sddm}"
        );
        assert!(sddm.contains("lock_on_start"));
        let greetd = autologin_hints(Some("greetd"), "ana", Some(Desktop::Hyprland)).join("\n");
        assert!(greetd.contains("command = \"Hyprland\""), "{greetd}");
        let gdm = autologin_hints(Some("gdm3"), "ana", Some(Desktop::Gnome)).join("\n");
        assert!(gdm.contains("/etc/gdm3/custom.conf") && !gdm.contains("lock_on_start"));
    }
}
