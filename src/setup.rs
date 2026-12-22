//! `ennyn-vnc setup`: everything a new machine needs, in one go. It asks before each step
//! that changes something outside `~/.config/ennyn-vnc`. The only root step, opening the
//! firewall, goes through pkexec, which asks for the password itself.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::{self, Settings};
use crate::config_edit::ConfigFile;
use crate::passwd::PasswordFile;

pub const APP_ID: &str = "io.github.hivezga.EnnynVnc";
const UNIT: &str = include_str!("../contrib/ennyn-vnc.service");
const LAUNCHER: &str = include_str!("../contrib/io.github.hivezga.EnnynVnc.desktop");
const AUTOSTART: &str = include_str!("../contrib/ennyn-vnc-tray.desktop");
const ICON: &str = include_str!("../contrib/icons/io.github.hivezga.EnnynVnc.svg");

#[derive(Debug, Default, Clone)]
pub struct Options {
    /// `Some(true)`: allow direct connections; `None`: ask.
    pub direct: Option<bool>,
    /// A Mac's SSH public key file to authorize.
    pub key: Option<PathBuf>,
    pub service: bool,
    pub tray: bool,
    /// Take the defaults instead of asking.
    pub yes: bool,
}

struct Ask {
    interactive: bool,
}

impl Ask {
    fn yes_no(&self, question: &str, default: bool) -> Result<bool> {
        if !self.interactive {
            return Ok(default);
        }
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        print!("{question} {hint} ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(match line.trim().to_ascii_lowercase().as_str() {
            "" => default,
            "y" | "yes" | "s" | "si" | "sí" => true,
            _ => false,
        })
    }
}

/// A systemd user unit that starts `exe serve` with the graphical session.
pub fn unit_text(exe: &Path) -> String {
    let quoted = systemd_quote(&exe.display().to_string());
    UNIT.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            if l.starts_with("ExecStart=") {
                format!("ExecStart={quoted} serve")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim_start()
        .to_string()
        + "\n"
}

fn systemd_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
    {
        s.to_string()
    } else {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
                .replace('$', "$$")
        )
    }
}

/// `Exec=` lines pointing at `tray`, so a copy outside PATH still starts.
fn desktop_text(template: &str, tray: &Path) -> String {
    let exec = desktop_exec_quote(&tray.display().to_string());
    template.replace("Exec=ennyn-vnc-tray", &format!("Exec={exec}"))
}

/// One `Exec=` argument as the Desktop Entry spec wants it: quoted when it holds a reserved
/// character, `%` doubled (field codes), and backslashes doubled again for the string value.
fn desktop_exec_quote(s: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    let arg = if s.chars().any(|c| RESERVED.contains(c)) {
        let mut q = String::from("\"");
        for c in s.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    } else {
        s.to_string()
    };
    arg.replace('%', "%%").replace('\\', "\\\\")
}

fn data_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home()?.join(".local/share")),
    }
}

fn config_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home()?.join(".config")),
    }
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context("HOME is not set")?,
    ))
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    println!("  wrote {}", path.display());
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let st = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("running systemctl")?;
    if !st.success() {
        bail!("systemctl --user {} failed", args.join(" "));
    }
    Ok(())
}

/// Writes the user unit that runs `exe` and enables it. Returns whether the unit changed.
pub fn install_service(exe: &Path) -> Result<bool> {
    let unit = config_home()?.join("systemd/user/ennyn-vnc.service");
    let text = unit_text(exe);
    let unit_changed = std::fs::read_to_string(&unit).ok().as_deref() != Some(text.as_str());
    if unit_changed {
        write(&unit, &text)?;
        systemctl(&["daemon-reload"])?;
    }
    systemctl(&["enable", "ennyn-vnc"])?;
    Ok(unit_changed)
}

/// Whether the user's unit is one [`install_service`] wrote for a program that is gone.
pub fn unit_program_is_gone() -> bool {
    config_home()
        .and_then(|c| {
            Ok(std::fs::read_to_string(
                c.join("systemd/user/ennyn-vnc.service"),
            )?)
        })
        .is_ok_and(|text| written_for(&text).is_some_and(|exe| !exe.exists()))
}

/// The program `text` starts, when [`unit_text`] wrote it and nobody edited it.
fn written_for(text: &str) -> Option<PathBuf> {
    let exec = text.lines().find_map(|l| l.strip_prefix("ExecStart="))?;
    let exe = PathBuf::from(exec.strip_suffix(" serve")?);
    (unit_text(&exe) == text).then_some(exe)
}

/// Installs the app menu entry, its icon, and the tray's autostart entry for `tray`. With
/// `replace` off, files that exist stay as they are.
pub fn install_tray(tray: &Path, replace: bool) -> Result<()> {
    let write = |path: &Path, text: &str| {
        if !replace && path.exists() {
            return Ok(());
        }
        write(path, text)
    };
    let data = data_home()?;
    write(
        &data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg")),
        ICON,
    )?;
    write(
        &data.join(format!("applications/{APP_ID}.desktop")),
        &desktop_text(LAUNCHER, tray),
    )?;
    write(
        &config_home()?.join("autostart/ennyn-vnc-tray.desktop"),
        &desktop_text(AUTOSTART, tray),
    )
}

pub fn run(dir: &Path, opts: Options) -> Result<()> {
    let ask = Ask {
        interactive: !opts.yes && std::io::stdin().is_terminal(),
    };
    config::ensure_dir(dir)?;
    let config_before = std::fs::read_to_string(dir.join("config.toml")).unwrap_or_default();
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("finding this program")?;

    println!("1. Screen Sharing login");
    match PasswordFile::load(&dir.join("passwd")) {
        Ok(p) => println!("  already set for {}", p.username()),
        Err(_) if ask.interactive => {
            let user = std::env::var("USER").context("USER is not set")?;
            let first = rpassword::prompt_password(format!(
                "  password Screen Sharing will ask for (name {user}): "
            ))?;
            let again = rpassword::prompt_password("  again: ")?;
            if first != again {
                bail!("the two entries differ; run setup again");
            }
            PasswordFile::create(&user, first.as_bytes())?.save(&dir.join("passwd"))?;
            println!("  saved");
        }
        Err(_) => println!("  not set: run `ennyn-vnc passwd`"),
    }

    println!("2. How the Mac connects");
    let settings = Settings::load(dir)?;
    let direct = match opts.direct {
        Some(d) => d,
        None => ask.yes_no(
            "  Allow direct connections (vnc:// on your network or VPN, listed in Finder)?\n  \
             Only the password is protected on the wire, so use it on a network you trust.",
            !settings.rfb_listen.is_empty(),
        )?,
    };
    let mut cfg = ConfigFile::load(dir)?;
    if direct && settings.rfb_listen.is_empty() {
        cfg.set_list("rfb_listen", &["[::]:5900".into()]);
    } else if !direct {
        cfg.set_list("rfb_listen", &[]);
    }
    cfg.save(dir)?;
    if let Some(key) = &opts.key {
        let line =
            std::fs::read_to_string(key).with_context(|| format!("reading {}", key.display()))?;
        let line = line.trim();
        russh::keys::PublicKey::from_openssh(line)
            .with_context(|| format!("{} is not an SSH public key", key.display()))?;
        let path = dir.join("authorized_keys");
        let mut keys = std::fs::read_to_string(&path).unwrap_or_default();
        if !keys.lines().any(|l| l.trim() == line) {
            if !keys.is_empty() && !keys.ends_with('\n') {
                keys.push('\n');
            }
            keys.push_str(line);
            keys.push('\n');
            config::write_private(&path, keys.as_bytes())?;
            println!("  added the key to {}", path.display());
        }
    }

    if opts.service {
        println!("3. Start with the desktop session");
        let unit_changed = install_service(&exe)?;
        let config_changed =
            std::fs::read_to_string(dir.join("config.toml")).unwrap_or_default() != config_before;
        let running = Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "ennyn-vnc"])
            .status()
            .is_ok_and(|s| s.success());
        if !running {
            systemctl(&["start", "ennyn-vnc"])?;
            println!("  ennyn-vnc is running and starts with each session");
        } else {
            // The running server's version shows whether this program was upgraded under it.
            let (version, viewers) =
                match crate::control::request(dir, &crate::control::Request::Status) {
                    Ok(crate::control::Reply::Status(s)) => (Some(s.version), s.viewers.len()),
                    _ => (None, 0),
                };
            let this = env!("CARGO_PKG_VERSION");
            let outdated = version.as_deref().is_some_and(|v| v != this);
            if !(unit_changed || config_changed || outdated) {
                println!("  ennyn-vnc is already running and starts with each session");
            } else if viewers == 0 {
                systemctl(&["restart", "ennyn-vnc"])?;
                if outdated {
                    println!("  restarted ennyn-vnc to run version {this}");
                } else {
                    println!("  restarted ennyn-vnc with the new settings");
                }
            } else {
                println!(
                    "  {viewers} viewer(s) connected, so ennyn-vnc keeps running as it is for now;\n  \
                     restart it later with: systemctl --user restart ennyn-vnc"
                );
            }
        }
    }

    let tray = exe.with_file_name("ennyn-vnc-tray");
    if opts.tray && tray.exists() {
        println!("4. Tray icon and settings window");
        install_tray(&tray, true)?;
        // Detached, so it outlives this command and does not hold its terminal.
        {
            use std::os::unix::process::CommandExt;
            let _ = Command::new(&tray)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .process_group(0)
                .spawn();
        }
        println!(
            "  the tray icon starts with each session; \"Ennyn-vnc\" in the app menu opens the settings"
        );
    }

    println!("5. Firewall");
    let settings = Settings::load(dir)?;
    match crate::firewall::status(&settings) {
        Ok(st) => {
            println!("  {}", st.summary());
            if st.manager.is_some() && !st.all_open() {
                let nets = crate::firewall::lan_networks();
                if nets.is_empty() {
                    println!("  this machine is on no private network to allow connections from");
                } else if ask.yes_no(
                    &format!(
                        "  Allow connections from {} (asks for your password)?",
                        nets.join(", ")
                    ),
                    false,
                )? {
                    match crate::firewall::open(&settings) {
                        Ok(st) => println!("  {}", st.summary()),
                        Err(e) => println!("  {e:#}"),
                    }
                } else {
                    println!("  later: `ennyn-vnc firewall open`, or the tray's settings window");
                }
            }
        }
        Err(e) => println!("  could not read the firewall rules: {e:#}"),
    }

    if let Ok(desktop) = crate::backend::detect(settings.desktop)
        && desktop == crate::backend::Desktop::Gnome
    {
        println!("6. GNOME");
        println!("  GNOME stops screen sharing while the screen is locked or blanked.");
        if ask.yes_no(
            "  Set Screen Blank to Never and turn off Automatic Screen Lock?",
            false,
        )? {
            for (schema, key, value) in [
                ("org.gnome.desktop.session", "idle-delay", "uint32 0"),
                ("org.gnome.desktop.screensaver", "lock-enabled", "false"),
            ] {
                let ok = Command::new("gsettings")
                    .args(["set", schema, key, value])
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    println!("  could not set {schema} {key}");
                }
            }
            println!("  done");
        }
    }

    println!("7. After a reboot");
    let desktop = crate::backend::detect(settings.desktop).ok();
    let user = std::env::var("USER").unwrap_or_else(|_| "you".into());
    if crate::unattended::is_default_config(dir) {
        for line in crate::unattended::autologin_hints(
            crate::unattended::display_manager().as_deref(),
            &user,
            desktop,
        ) {
            println!("  {line}");
        }
    }

    println!();
    if settings.rfb_listen.is_empty() {
        println!("On the Mac: write the launcher with `ennyn-vnc launcher --host THIS-MACHINE`");
        println!("and double-click it there (needs the Mac's SSH key in authorized_keys).");
    } else {
        println!(
            "On the Mac: open Finder > Network > {}, or Screen Sharing with vnc://{}.local",
            settings.name.clone().unwrap_or_else(config::host_name),
            config::host_name()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_points_at_the_program_and_drops_comments() {
        let u = unit_text(Path::new("/usr/bin/ennyn-vnc"));
        assert!(u.contains("ExecStart=/usr/bin/ennyn-vnc serve"), "{u}");
        assert!(!u.contains('#'));
        assert!(u.starts_with("[Unit]"));
        let spaced = unit_text(Path::new("/opt/my apps/ennyn-vnc"));
        assert!(
            spaced.contains("ExecStart=\"/opt/my apps/ennyn-vnc\" serve"),
            "{spaced}"
        );
    }

    #[test]
    fn edited_units_are_not_ours() {
        let exe = Path::new("/home/a/.local/bin/ennyn-vnc");
        let u = unit_text(exe);
        assert_eq!(written_for(&u).as_deref(), Some(exe));
        assert_eq!(written_for(&u.replace(" serve", " serve --no-ssh")), None);
        assert_eq!(written_for(&format!("{u}# mine\n")), None);
    }

    #[test]
    fn desktop_files_point_at_the_tray() {
        let t = desktop_text(LAUNCHER, Path::new("/home/a/.local/bin/ennyn-vnc-tray"));
        assert!(
            t.contains("Exec=/home/a/.local/bin/ennyn-vnc-tray --settings"),
            "{t}"
        );
        let a = desktop_text(AUTOSTART, Path::new("/usr/bin/ennyn-vnc-tray"));
        assert!(a.contains("Exec=/usr/bin/ennyn-vnc-tray\n"), "{a}");
        let odd = desktop_text(AUTOSTART, Path::new("/opt/my $apps/100%/ennyn-vnc-tray"));
        assert!(
            odd.contains(r#"Exec="/opt/my \\$apps/100%%/ennyn-vnc-tray""#),
            "{odd}"
        );
        assert!(
            unit_text(Path::new("/opt/$x/ennyn-vnc"))
                .contains("ExecStart=\"/opt/$$x/ennyn-vnc\" serve")
        );
    }
}
