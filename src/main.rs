use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use tracing::{info, warn};

use ennyn_vnc::config::{self, Settings};
use ennyn_vnc::input::KeyboardConfig;
use ennyn_vnc::passwd::PasswordFile;
use ennyn_vnc::rfb::{self, AuthConfig};
use ennyn_vnc::{backend, bonjour, launcher, ssh};

/// Share this Wayland desktop with the Mac's Screen Sharing app, through an SSH tunnel or
/// directly on a LAN or VPN.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Directory holding config.toml, passwd, authorized_keys and the SSH host key.
    #[arg(long, global = true, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the RFB server and the SSH listener.
    Serve {
        /// Serve a moving test pattern instead of the desktop, with no input or clipboard.
        #[arg(long)]
        test_pattern: bool,
        /// Do not start the SSH listener (use another tunnel, such as openssh-server).
        #[arg(long)]
        no_ssh: bool,
    },
    /// Set the name and password that Screen Sharing asks for.
    Passwd {
        /// User name. Default: your login name.
        #[arg(long)]
        user: Option<String>,
    },
    /// Write the double-click launcher for the Mac.
    Launcher {
        /// Address of this machine as the Mac reaches it (host name or IP).
        #[arg(long)]
        host: String,
        /// Private key file on the Mac to log in with, such as ~/.ssh/id_ed25519.
        /// Default: whatever keys ssh on the Mac uses by itself.
        #[arg(long, value_name = "PATH")]
        ssh_key: Option<String>,
        /// Where to write it. Default: ./ennyn-connect.command
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Show what `serve` would use: files, monitor, keys.
    Check,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ENNYN_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let dir = match cli.config_dir {
        Some(d) => d,
        None => config::config_dir()?,
    };
    match cli.command {
        Command::Serve {
            test_pattern,
            no_ssh,
        } => serve(&dir, test_pattern, no_ssh),
        Command::Passwd { user } => passwd(&dir, user),
        Command::Launcher {
            host,
            ssh_key,
            output,
        } => write_launcher(&dir, &host, ssh_key.as_deref(), output),
        Command::Check => check(&dir),
    }
}

fn passwd(dir: &Path, user: Option<String>) -> Result<()> {
    config::ensure_dir(dir)?;
    let user = match user.or_else(|| std::env::var("USER").ok()) {
        Some(u) => u,
        None => bail!("pass --user: USER is not set"),
    };
    let first = rpassword::prompt_password(format!("New Screen Sharing password for {user}: "))?;
    let again = rpassword::prompt_password("Again: ")?;
    if first != again {
        bail!("the two entries differ; nothing was changed");
    }
    let path = dir.join("passwd");
    PasswordFile::create(&user, first.as_bytes())?.save(&path)?;
    println!(
        "Saved to {}. Log in to Screen Sharing as {user}.",
        path.display()
    );
    println!("A running server picks this up at the next login.");
    Ok(())
}

/// Checks credentials against the file as it is now, so `passwd` needs no restart.
struct LivePasswordFile(PathBuf);

impl ennyn_vnc::auth::Authenticator for LivePasswordFile {
    fn verify(&self, username: &str, password: &[u8]) -> bool {
        match PasswordFile::load(&self.0) {
            Ok(p) => p.verify(username, password),
            Err(e) => {
                warn!("login refused: {e:#}");
                false
            }
        }
    }
}

fn serve(dir: &Path, test_pattern: bool, no_ssh: bool) -> Result<()> {
    config::ensure_dir(dir)?;
    let settings = Settings::load(dir)?;
    let passwd_path = dir.join("passwd");
    let user = PasswordFile::load(&passwd_path)
        .context("no usable password yet; run `ennyn-vnc passwd` first")?
        .username()
        .to_string();

    let auth = AuthConfig {
        dh: Some(Arc::new(LivePasswordFile(passwd_path))),
        srp: None,
    };
    let name = settings.name.clone().unwrap_or_else(config::host_name);
    let mut cfg = rfb::Config::new(name.clone(), 1920, 1080, auth);
    if !test_pattern {
        let desktop = backend::detect(settings.desktop)?;
        let monitors = backend::monitors(desktop)?;
        let output = backend::pick_output(settings.output.as_deref(), &monitors)?;
        let monitor = monitors
            .iter()
            .find(|m| m.name == output)
            .expect("pick_output returns a listed monitor")
            .clone();
        info!(%desktop, output = %monitor.name, "sharing");
        let keyboard = KeyboardConfig {
            layout: settings.keyboard.layout.clone(),
            variant: settings.keyboard.variant.clone(),
            ..KeyboardConfig::default()
        };
        let b = backend::open(
            desktop,
            &monitor,
            keyboard,
            settings.input,
            settings.clipboard,
        )?;
        cfg.frame_source = b.frame_source;
        cfg.cursor_source = backend::cursor_factory(monitor.scale);
        cfg.input = b.input;
        if let Some(cb) = b.clipboard {
            cfg.clipboard = Some(Arc::new(ennyn_vnc::clipboard::TextBridge::new(cb.clone())));
            cfg.clipboard_backend = Some(cb);
        }
    }

    let rfb_addr = SocketAddr::from(([127, 0, 0, 1], settings.rfb_port));
    for addr in &settings.rfb_listen {
        warn!(
            %addr,
            "Screen Sharing can connect here without the SSH tunnel; only the password is \
             protected, so keep this address on a LAN or VPN"
        );
    }
    let ssh_server = if no_ssh {
        None
    } else {
        let keys = dir.join("authorized_keys");
        if ssh::read_authorized_keys(&keys).is_empty() {
            warn!(
                "{} has no keys: nobody can log in to the SSH listener yet",
                keys.display()
            );
        }
        Some(ssh::SshServer {
            listen: settings.ssh_listen,
            rfb_port: settings.rfb_port,
            host_key: ssh::load_or_create_host_key(&dir.join("ssh_host_ed25519_key"))?,
            authorized_keys: keys,
        })
    };
    info!(user = %user, "Screen Sharing login is type 30 (name and password)");

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
            let stopped = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
                let _ = rx.wait_for(|s| *s).await;
            };
            tokio::spawn(async move {
                shutdown_signal().await;
                info!("stopping");
                let _ = stop_tx.send(true);
            });
            let listeners = rfb::bind_listeners(rfb_addr, &settings.rfb_listen).await?;
            if settings.bonjour
                && let Some((port, targets)) =
                    bonjour::plan(&settings.rfb_listen, bonjour::interface_of)
            {
                // Dropped with the runtime at exit; Avahi withdraws the record then.
                tokio::spawn(bonjour::advertise(name, port, targets));
            }
            let rfb_task = rfb::serve_on(listeners, Arc::new(cfg), stopped(stop_rx.clone()));
            // try_join: if either listener fails (a port already taken, say), stop the
            // other too, so the failure is reported and a service manager can restart us.
            match ssh_server {
                Some(s) => tokio::try_join!(rfb_task, s.run(stopped(stop_rx))).map(|_| ()),
                None => rfb_task.await,
            }
        })
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

fn write_launcher(
    dir: &Path,
    host: &str,
    ssh_key: Option<&str>,
    output: Option<PathBuf>,
) -> Result<()> {
    let settings = Settings::load(dir)?;
    config::ensure_dir(dir)?;
    let key = ssh::load_or_create_host_key(&dir.join("ssh_host_ed25519_key"))?;
    let key_line = key
        .public_key()
        .to_openssh()
        .context("encoding the host key")?;
    let script = launcher::script(
        host,
        settings.ssh_listen.port(),
        settings.rfb_port,
        Some(&key_line),
        ssh_key,
    )?;
    let path = output.unwrap_or_else(|| PathBuf::from("ennyn-connect.command"));
    std::fs::write(&path, script).with_context(|| format!("writing {}", path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    println!("Wrote {}.", path.display());
    println!("Copy it to the Mac and double-click it. If the copy loses the executable bit,");
    println!("run `chmod +x` on it there once.");
    Ok(())
}

fn check(dir: &Path) -> Result<()> {
    let settings = Settings::load(dir)?;
    println!("config directory   {}", dir.display());
    match PasswordFile::load(&dir.join("passwd")) {
        Ok(p) => println!("Screen Sharing user {}", p.username()),
        Err(_) => println!("Screen Sharing user (none: run `ennyn-vnc passwd`)"),
    }
    let keys = ssh::read_authorized_keys(&dir.join("authorized_keys"));
    println!("authorized SSH keys {}", keys.len());
    for k in &keys {
        println!("  {} {}", ssh::fingerprint(k), k.comment());
    }
    let host_key = dir.join("ssh_host_ed25519_key");
    if host_key.exists() {
        let k = russh::keys::load_secret_key(&host_key, None)?;
        println!("SSH host key        {}", ssh::fingerprint(k.public_key()));
    } else {
        println!("SSH host key        (created on first `serve`)");
    }
    println!("SSH listener        {}", settings.ssh_listen);
    println!("RFB server          127.0.0.1:{}", settings.rfb_port);
    for addr in &settings.rfb_listen {
        println!("RFB server (direct) {addr}");
    }
    let bonjour_plan = bonjour::plan(&settings.rfb_listen, bonjour::interface_of);
    match (settings.bonjour, bonjour_plan) {
        (true, Some((port, _))) => println!(
            "Bonjour             {} as {:?}, port {port}",
            bonjour::SERVICE_TYPE,
            settings.name.clone().unwrap_or_else(config::host_name)
        ),
        (true, None) => {
            println!("Bonjour             (nothing to advertise: no reachable rfb_listen)")
        }
        (false, _) => println!("Bonjour             off"),
    }
    println!(
        "keyboard layout     {} {}",
        settings.keyboard.layout, settings.keyboard.variant
    );
    match backend::detect(settings.desktop) {
        Ok(desktop) => {
            println!("desktop             {desktop}");
            match backend::monitors(desktop) {
                Ok(m) => {
                    for mon in &m {
                        println!(
                            "monitor             {} {}x{}",
                            mon.name, mon.width, mon.height
                        );
                    }
                    match backend::pick_output(settings.output.as_deref(), &m) {
                        Ok(o) => println!("sharing             {o}"),
                        Err(e) => println!("sharing             (error: {e:#})"),
                    }
                }
                Err(e) => println!("monitors            (error: {e:#})"),
            }
        }
        Err(e) => println!("desktop             (error: {e:#})"),
    }
    Ok(())
}
