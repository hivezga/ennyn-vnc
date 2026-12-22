use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tracing::{info, warn};

use ennyn_vnc::config::{self, Settings};
use ennyn_vnc::input::KeyboardConfig;
use ennyn_vnc::passwd::PasswordFile;
use ennyn_vnc::rfb::{self, AuthConfig};
use ennyn_vnc::{backend, bonjour, control, launcher, ssh};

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
    /// Set up this machine: password, how the Mac connects, a service that starts with the
    /// desktop session, the tray icon, and the firewall. Asks before each
    /// change outside ~/.config/ennyn-vnc.
    Setup {
        /// Allow direct vnc:// connections on the local network or VPN.
        #[arg(long, conflicts_with = "no_direct")]
        direct: bool,
        /// Only connections through SSH.
        #[arg(long)]
        no_direct: bool,
        /// A Mac's SSH public key file (such as id_ed25519.pub) to authorize.
        #[arg(long, value_name = "FILE")]
        key: Option<PathBuf>,
        /// Do not install or start the systemd user service.
        #[arg(long)]
        no_service: bool,
        /// Do not install the tray icon's autostart and launcher entries.
        #[arg(long)]
        no_tray: bool,
        /// Take the defaults instead of asking.
        #[arg(long, short)]
        yes: bool,
    },
    /// Show the running server's monitors, shared monitor and connected viewers.
    Status,
    /// Switch the running server to another monitor, for new and connected viewers.
    /// `auto` means the focused one at each new connection. Not saved in config.toml.
    Output {
        /// Monitor name from `ennyn-vnc status`, or `auto`.
        name: String,
    },
    /// Disconnect every viewer, or the one with this id from `ennyn-vnc status`.
    Disconnect { id: Option<u64> },
    /// Let a waiting viewer in (with `approve = true`); the id is in `ennyn-vnc status`.
    Approve {
        id: u64,
        /// Let it watch only.
        #[arg(long)]
        view_only: bool,
    },
    /// Turn a waiting viewer away.
    Deny { id: u64 },
    /// Show whether the firewall (ufw or firewalld) lets the Mac in, or open or close the
    /// ports. Opening allows only the networks this machine is on; both ask for your password.
    Firewall { action: Option<FirewallAction> },
}

#[derive(Clone, Copy, ValueEnum)]
enum FirewallAction {
    /// Allow Ennyn-vnc's ports from this machine's networks.
    Open,
    /// Remove every rule that lets traffic in to Ennyn-vnc's ports, and those `open` added
    /// for earlier settings.
    Close,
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
        Command::Status => status(&dir),
        Command::Setup {
            direct,
            no_direct,
            key,
            no_service,
            no_tray,
            yes,
        } => ennyn_vnc::setup::run(
            &dir,
            ennyn_vnc::setup::Options {
                direct: (direct || no_direct).then_some(direct),
                key,
                service: !no_service,
                tray: !no_tray,
                yes,
            },
        ),
        Command::Output { name } => {
            let name = (name != "auto").then_some(name);
            match control::request(&dir, &control::Request::SetOutput { name })? {
                control::Reply::Output(o) => {
                    println!("Sharing {o}.");
                    Ok(())
                }
                other => reply_error(other),
            }
        }
        Command::Approve { id, view_only } => {
            let answer = if view_only {
                ennyn_vnc::approval::Answer::ViewOnly
            } else {
                ennyn_vnc::approval::Answer::Control
            };
            answer_request(&dir, id, answer)
        }
        Command::Deny { id } => answer_request(&dir, id, ennyn_vnc::approval::Answer::Deny),
        Command::Firewall { action } => firewall(&dir, action),
        Command::Disconnect { id } => {
            match control::request(&dir, &control::Request::Disconnect { id })? {
                control::Reply::Disconnected(n) => {
                    println!("Disconnected {n} viewer(s).");
                    Ok(())
                }
                other => reply_error(other),
            }
        }
    }
}

fn firewall(dir: &Path, action: Option<FirewallAction>) -> Result<()> {
    use ennyn_vnc::firewall as fw;
    let settings = Settings::load(dir)?;
    let st = fw::status(&settings)?;
    let cmds = match action {
        None => {
            println!("{}", st.summary());
            for r in &st.rules {
                println!("  allowed: {r}");
            }
            for r in &st.leftover {
                println!("  allowed, not needed (close removes it): {r}");
            }
            if st.manager.is_some() && !st.all_open() {
                println!(
                    "`ennyn-vnc firewall open` allows: {}",
                    fw::lan_networks().join(", ")
                );
            }
            return Ok(());
        }
        Some(FirewallAction::Open) => fw::open_commands(&st, &fw::lan_networks())?,
        Some(FirewallAction::Close) => fw::close_commands(&st, &[])?,
    };
    if cmds.is_empty() {
        println!("Nothing to change. {}", st.summary());
        return Ok(());
    }
    println!("Running as root:");
    for c in &cmds {
        println!("  {}", c.join(" "));
    }
    fw::run_as_root(&cmds)?;
    println!("{}", fw::status(&settings)?.summary());
    Ok(())
}

fn answer_request(dir: &Path, id: u64, answer: ennyn_vnc::approval::Answer) -> Result<()> {
    match control::request(dir, &control::Request::Answer { id, answer })? {
        control::Reply::Answered(true) => {
            println!("Done.");
            Ok(())
        }
        control::Reply::Answered(false) => bail!("no viewer {id} is waiting"),
        other => reply_error(other),
    }
}

fn reply_error(reply: control::Reply) -> Result<()> {
    match reply {
        control::Reply::Error(e) => bail!("{e}"),
        other => bail!("unexpected reply: {other:?}"),
    }
}

fn status(dir: &Path) -> Result<()> {
    let s = match control::request(dir, &control::Request::Status)? {
        control::Reply::Status(s) => s,
        other => return reply_error(other),
    };
    println!("ennyn-vnc {} running", s.version);
    match &s.desktop {
        Some(d) => println!("desktop   {d}"),
        None => println!("desktop   (test pattern)"),
    }
    println!(
        "output    {}",
        s.output
            .as_deref()
            .unwrap_or("auto (the focused monitor at each connection)")
    );
    for m in &s.monitors {
        let focus = if m.focused { "  (focused)" } else { "" };
        println!("monitor   {} {}x{}{focus}", m.name, m.width, m.height);
    }
    for p in &s.waiting {
        println!(
            "waiting   #{} {} from {}: `ennyn-vnc approve {}` or `ennyn-vnc deny {}`",
            p.id, p.user, p.peer, p.id, p.id
        );
    }
    if s.viewers.is_empty() {
        println!("viewers   none");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for v in &s.viewers {
        let mins = now.saturating_sub(v.since) / 60;
        println!("viewer    #{} {} from {}, {mins} min", v.id, v.user, v.peer);
    }
    Ok(())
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
    let started_with = settings.clone();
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
    cfg.stream_encryption = settings.encrypt;
    cfg.view_only = settings.view_only;
    let approvals = Arc::new(ennyn_vnc::approval::Approvals::with_notifications());
    if settings.approve {
        cfg.approvals = Some(approvals.clone());
    }
    let mut selection = None;
    if !test_pattern {
        let desktop = backend::detect(settings.desktop)?;
        let virtual_size = settings
            .virtual_display
            .as_deref()
            .map(backend::virtual_output::parse_size)
            .transpose()?;
        let sel = backend::Selection::new(desktop, settings.output.clone(), virtual_size);
        let monitor = sel.resolve()?;
        info!(%desktop, output = %monitor.name, "sharing");
        if settings.lock_on_start
            && let Err(e) = ennyn_vnc::unattended::lock_once(desktop)
        {
            warn!("{e:#}");
        }
        if settings.output.is_none() && backend::monitors(desktop)?.len() > 1 {
            info!(
                "several monitors: each viewer gets the focused one when it connects; \
                 set `output` in config.toml, or run `ennyn-vnc output NAME`, to choose"
            );
        }
        let keyboard = KeyboardConfig {
            layout: settings.keyboard.layout.clone(),
            variant: settings.keyboard.variant.clone(),
            ..KeyboardConfig::default()
        };
        let b = backend::open(sel.clone(), keyboard, settings.input, settings.clipboard)?;
        cfg.output_generation = Some(sel.generation());
        selection = Some(sel);
        cfg.frame_source = b.frame_source;
        cfg.cursor_source = b.cursor;
        cfg.input = b.input;
        if let Some(cb) = b.clipboard {
            cfg.clipboard = Some(Arc::new(ennyn_vnc::clipboard::TextBridge::new(cb.clone())));
            cfg.clipboard_backend = Some(cb);
        }
    }

    let control_path = match control::socket_path(dir) {
        Ok(p) => Some(p),
        Err(e) => {
            warn!(
                "no control socket ({e:#}); `ennyn-vnc status` and the tray cannot reach this server"
            );
            None
        }
    };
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
    let config_dir = dir.to_path_buf();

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
            let control_server = control::Server {
                selection,
                viewers: cfg.viewers.clone(),
                approvals,
                settings: Some((config_dir, started_with)),
            };
            let control_stop = stopped(stop_rx.clone());
            // The socket is a convenience: only another server with this config directory
            // (which would also clash on the ports) stops this one.
            let control = async move {
                let Some(path) = control_path else {
                    return Ok(());
                };
                match control_server.run(path, control_stop).await {
                    Err(e) if e.downcast_ref::<control::AlreadyRunning>().is_some() => Err(e),
                    Err(e) => {
                        warn!("control socket: {e:#}");
                        Ok(())
                    }
                    Ok(()) => Ok(()),
                }
            };
            let rfb_task = rfb::serve_on(listeners, Arc::new(cfg), stopped(stop_rx.clone()));
            let ssh_task = async {
                match ssh_server {
                    Some(s) => s.run(stopped(stop_rx)).await,
                    None => Ok(()),
                }
            };
            // try_join: if one part fails (a port already taken, say), stop the others too,
            // so the failure is reported and a service manager can restart us.
            tokio::try_join!(rfb_task, ssh_task, control).map(|_| ())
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
