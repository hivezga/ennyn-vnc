//! Settings and file locations. Everything lives under `~/.config/ennyn-vnc`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

pub const DEFAULT_RFB_PORT: u16 = 5900;
pub const DEFAULT_SSH_PORT: u16 = 5922;

/// `config.toml`. Every key is optional.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Monitor to share, as Hyprland names it (`hyprctl monitors`). Default: the only
    /// monitor, or the focused one when there are several.
    pub output: Option<String>,
    /// Name shown in the Screen Sharing window title. Default: the host name.
    pub name: Option<String>,
    /// Loopback port of the RFB server.
    pub rfb_port: u16,
    /// Address of the SSH listener. Default `[::]:5922`, which takes IPv4 and IPv6.
    pub ssh_listen: SocketAddr,
    /// Inject the viewer's keyboard and pointer.
    pub input: bool,
    /// Share the clipboard.
    pub clipboard: bool,
    pub keyboard: Keyboard,
}

/// The Linux keymap used for injected keys. The Mac sends key positions, so this should
/// name the same layout the Mac uses.
#[derive(Debug, Deserialize, PartialEq)]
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
            output: None,
            name: None,
            rfb_port: DEFAULT_RFB_PORT,
            // `[::]` also accepts IPv4 on Linux unless net.ipv6.bindv6only is set.
            ssh_listen: SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, DEFAULT_SSH_PORT)),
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
}

/// `$XDG_CONFIG_HOME/ennyn-vnc`, or `~/.config/ennyn-vnc`.
pub fn config_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base.join("ennyn-vnc"))
}

/// Creates the config directory, private to the user.
pub fn ensure_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Writes a file readable only by the user, replacing it atomically.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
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
    fn empty_file_is_defaults() {
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
    }

    #[test]
    fn reads_every_key() {
        let s: Settings = toml::from_str(
            "output = \"DP-3\"\nname = \"desk\"\nrfb_port = 5999\nssh_listen = \"127.0.0.1:6022\"\n\
             input = false\nclipboard = false\n[keyboard]\nlayout = \"latam\"\n",
        )
        .unwrap();
        assert_eq!(s.output.as_deref(), Some("DP-3"));
        assert_eq!(s.rfb_port, 5999);
        assert_eq!(s.ssh_listen.port(), 6022);
        assert!(!s.input && !s.clipboard);
        assert_eq!(s.keyboard.layout, "latam");
        assert_eq!(s.keyboard.variant, "");
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(toml::from_str::<Settings>("outptu = \"DP-3\"").is_err());
    }
}
