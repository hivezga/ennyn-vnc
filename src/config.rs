//! Settings and file locations. Everything lives under `~/.config/ennyn-vnc`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

pub const DEFAULT_RFB_PORT: u16 = 5900;
pub const DEFAULT_SSH_PORT: u16 = 5922;

/// `config.toml`. Every key is optional.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Desktop to drive: `hyprland`, `gnome`, `kde`, `sway` or `niri`. Default: detected.
    pub desktop: Option<crate::backend::Desktop>,
    /// Monitor to share, by connector name (`ennyn-vnc check` lists them). Default: the only
    /// monitor, or the focused one (GNOME: the primary one) when there are several.
    pub output: Option<String>,
    /// Give viewers a display of this size (`1920x1080`) that exists only for them, instead
    /// of a monitor. Default: off.
    pub virtual_display: Option<String>,
    /// Name shown in the Screen Sharing window title. Default: the host name.
    pub name: Option<String>,
    /// Loopback port of the RFB server.
    pub rfb_port: u16,
    /// More addresses for the RFB server, so Screen Sharing can connect without the SSH
    /// tunnel. Only the password is protected on these: use a LAN or VPN address.
    pub rfb_listen: Vec<SocketAddr>,
    /// Advertise the `rfb_listen` port with Bonjour (through Avahi), so the machine shows up
    /// in Finder's Network list. Has no effect without a reachable `rfb_listen` address.
    pub bonjour: bool,
    /// Address of the SSH listener. Default `[::]:5922`, which takes IPv4 and IPv6.
    pub ssh_listen: SocketAddr,
    /// Offer Screen Sharing's encryption of the whole session (picture, keys, clipboard),
    /// not just the password. Off until it has been checked against a real Mac.
    pub encrypt: bool,
    /// Ask the person at this computer to allow each viewer (a notification with Allow,
    /// View only and Deny). Off: the password is enough.
    pub approve: bool,
    /// Viewers only watch: keys, pointer and clipboard from them are ignored.
    pub view_only: bool,
    /// Lock the session when the server starts with it (once per boot), for automatic login:
    /// the viewer unlocks it by typing the password. Not on GNOME.
    pub lock_on_start: bool,
    /// Inject the viewer's keyboard and pointer.
    pub input: bool,
    /// Share the clipboard.
    pub clipboard: bool,
    pub keyboard: Keyboard,
}

/// The Linux keymap used for injected keys on Hyprland. The Mac sends key positions, so this
/// should name the same layout the Mac uses. GNOME and KDE use the desktop's own layout.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Keyboard {
    pub layout: String,
    pub variant: String,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            layout: "us".into(),
            variant: String::new(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            desktop: None,
            output: None,
            virtual_display: None,
            name: None,
            rfb_port: DEFAULT_RFB_PORT,
            rfb_listen: Vec::new(),
            bonjour: true,
            // `[::]` also accepts IPv4 on Linux unless net.ipv6.bindv6only is set.
            ssh_listen: SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, DEFAULT_SSH_PORT)),
            encrypt: false,
            approve: false,
            view_only: false,
            lock_on_start: false,
            input: true,
            clipboard: true,
            keyboard: Keyboard::default(),
        }
    }
}

impl Settings {
    /// Reads `config.toml`; a missing file means defaults.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("in {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Whether a server running with `self` must restart to use `new`. The monitor is the
    /// one setting that changes without a restart, and `lock_on_start` is only for the next
    /// start.
    pub fn needs_restart(&self, new: &Self) -> bool {
        let mut old = self.clone();
        old.output.clone_from(&new.output);
        old.lock_on_start = new.lock_on_start;
        old != *new
    }
}

/// `$XDG_CONFIG_HOME/ennyn-vnc`, or `~/.config/ennyn-vnc`.
pub fn config_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base.join("ennyn-vnc"))
}

/// Creates the config directory, private to the user. An existing directory keeps its
/// permissions (it may be one the user shares on purpose); a warning says if others can
/// read it.
pub fn ensure_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if let Ok(meta) = std::fs::metadata(dir) {
        anyhow::ensure!(meta.is_dir(), "{} is not a directory", dir.display());
        if meta.permissions().mode() & 0o077 != 0 {
            tracing::warn!(
                "{} can be read by other users; consider chmod 700",
                dir.display()
            );
        }
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// Writes a file readable only by the user, replacing it atomically.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    // A leftover temp file would keep its old permissions if reopened; start afresh.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing {}", tmp.display())),
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(contents)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

pub fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_monitor_changes_without_a_restart() {
        let running = Settings::default();
        let mut new = Settings {
            output: Some("DP-1".into()),
            ..Default::default()
        };
        assert!(!running.needs_restart(&new));
        new.approve = true;
        assert!(running.needs_restart(&new));
    }

    #[test]
    fn empty_file_is_defaults() {
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
    }

    #[test]
    fn reads_every_key() {
        let s: Settings = toml::from_str(
            "output = \"DP-3\"\nname = \"desk\"\nrfb_port = 5999\nssh_listen = \"127.0.0.1:6022\"\n\
             rfb_listen = [\"0.0.0.0:5999\", \"[fd7a::1]:5901\"]\n\
             bonjour = false\ninput = false\nclipboard = false\n[keyboard]\nlayout = \"latam\"\n",
        )
        .unwrap();
        assert_eq!(s.output.as_deref(), Some("DP-3"));
        assert_eq!(s.rfb_port, 5999);
        assert_eq!(
            s.rfb_listen,
            [
                "0.0.0.0:5999".parse().unwrap(),
                "[fd7a::1]:5901".parse().unwrap()
            ]
        );
        assert_eq!(s.ssh_listen.port(), 6022);
        assert!(!s.input && !s.clipboard && !s.bonjour);
        assert_eq!(s.keyboard.layout, "latam");
        assert_eq!(s.keyboard.variant, "");
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(toml::from_str::<Settings>("outptu = \"DP-3\"").is_err());
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ennyn-config-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn stale_temp_file_does_not_loosen_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("passwd");
        let tmp = dir.join("passwd.tmp");
        std::fs::write(&tmp, b"old").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"secret").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        assert!(!tmp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn ensure_dir_creates_private_and_leaves_existing_alone() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch("dir");
        let fresh = base.join("a/ennyn-vnc");
        ensure_dir(&fresh).unwrap();
        let fresh_mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        let shared = base.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_dir(&shared).unwrap();
        let shared_mode = std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
        let file = base.join("file");
        std::fs::write(&file, b"").unwrap();
        let not_dir = ensure_dir(&file);
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(fresh_mode & 0o077, 0, "new directory is {fresh_mode:o}");
        assert_eq!(shared_mode, 0o755);
        assert!(not_dir.is_err());
    }
}
