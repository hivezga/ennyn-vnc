// From wayshare (https://github.com/wesleygrimes/wayshare) at commit 257791a4, Apache-2.0.
// See NOTICE. Changes for Ennyn-vnc, if any, are listed below this line.
// Ennyn-vnc: Config carries the shared pre-login connection limit. The server accepts on
// several listeners (loopback plus any `rfb_listen` addresses).

pub mod clipboard;
pub mod crypt;
pub mod dh;
pub mod encode;
pub mod handshake;
pub mod media;
pub mod messages;
pub mod pixel;
pub mod pseudo;
pub mod session;
pub mod srp;

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::net::TcpListener;
use tracing::{Instrument, info, info_span, warn};

pub use crate::input::InputFactory;
pub use crate::source::{CursorSourceFactory, FrameSourceFactory};
pub use handshake::AuthConfig;

pub struct DeviceInfo {
    pub identifier: String,
    pub color: String,
    pub enclosure_color: String,
}

pub struct Config {
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub auth: AuthConfig,
    pub clipboard: Option<Arc<dyn clipboard::Clipboard>>,
    pub hp: Option<Arc<dyn media::HpBackend>>,
    /// Apple in-band stream encryption (encoding 1103). Unverified against the real client.
    pub stream_encryption: bool,
    pub device_info: Option<DeviceInfo>,
    /// Creates the framebuffer source for each session. Defaults to a test pattern.
    pub frame_source: FrameSourceFactory,
    /// Bumped when the shared monitor changes; running sessions then recreate their frame
    /// source, cursor and input from the factories.
    pub output_generation: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// Logged-in sessions, for status and disconnecting.
    pub viewers: Arc<crate::viewers::Viewers>,
    /// With `approve = true`: someone at the machine must allow each login.
    pub approvals: Option<Arc<crate::approval::Approvals>>,
    /// Every viewer only watches.
    pub view_only: bool,
    /// Held while a session makes its capture, cursor and input (see `session::run`).
    pub setup_lock: Arc<tokio::sync::Mutex<()>>,
    pub cursor_source: CursorSourceFactory,
    pub display: Option<Arc<dyn DisplayControl>>,
    /// Apple shared pasteboard. Also set `clipboard` to a `TextBridge` over it for msgs 3/6.
    pub clipboard_backend: Option<Arc<dyn crate::clipboard::ClipboardBackend>>,
    /// Injects viewer input. `None` logs it only.
    pub input: Option<InputFactory>,
    /// Shared limit on connections that have not logged in yet.
    pub pending: handshake::PendingSlots,
}

/// Identifies one viewer connection; backends use it to own and release shared resources.
pub type SessionId = u64;

/// Applied result of a client display request (msg 29).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedDisplay {
    pub pixels: (u16, u16),
    pub points: (u16, u16),
    pub scale: f64,
}

/// Manages display changes owned by authenticated sessions.
pub trait DisplayControl: Send + Sync {
    /// Called after authentication with session teardown already armed.
    fn session_started(&self, _session: SessionId) -> Result<()> {
        Ok(())
    }
    /// Returns `None` when another session already owns the output's mode.
    fn configure(
        &self,
        session: SessionId,
        request: &crate::display::apple::DisplayRequest,
    ) -> Result<Option<AppliedDisplay>>;
    /// Fits a pixel size at the output's current scale. Shares ownership with RFB.
    fn configure_size(
        &self,
        _session: SessionId,
        _width: u32,
        _height: u32,
    ) -> Result<Option<AppliedDisplay>> {
        Ok(None)
    }
    /// Releases this session's display changes, even if session startup failed.
    fn restore(&self, session: SessionId) -> Result<()>;
}

impl Config {
    pub fn new(name: impl Into<String>, width: u16, height: u16, auth: AuthConfig) -> Self {
        Self {
            name: name.into(),
            width,
            height,
            auth,
            clipboard: None,
            hp: None,
            stream_encryption: false,
            device_info: None,
            display: None,
            input: None,
            clipboard_backend: None,
            pending: handshake::PendingSlots::default(),
            output_generation: None,
            viewers: Arc::default(),
            approvals: None,
            view_only: false,
            setup_lock: Arc::default(),
            frame_source: Arc::new(move || {
                Ok(Box::new(crate::source::TestPattern::new(width, height))
                    as Box<dyn crate::source::FrameSource>)
            }),
            cursor_source: Arc::new(|| Box::new(crate::source::TestCursor::default())),
        }
    }

    /// Client message types for the ServerInit bitmap: only ones we parse and act on.
    /// HP (28/29) is left out when the backend is busy with another viewer.
    pub fn server_cmds(&self, peer: std::net::IpAddr) -> Vec<u8> {
        let mut cmds = handshake::BASE_CLIENT_MESSAGES.to_vec();
        if self.stream_encryption {
            cmds.push(handshake::MSG_SET_ENCRYPTION);
        }
        if self.clipboard_backend.is_some() {
            cmds.extend(crate::clipboard::proto::CLIENT_MSGS);
        }
        if self.hp.as_ref().is_some_and(|hp| hp.available(peer)) {
            cmds.push(handshake::MSG_MEDIA_STREAM_CONFIG);
            cmds.push(handshake::MSG_SET_DISPLAY_CONFIG);
        }
        cmds.sort_unstable();
        cmds.dedup();
        cmds
    }
}

/// Binds the loopback address the SSH tunnel uses, plus `extra`. A wildcard or identical
/// extra address on the loopback's port already covers loopback, so loopback is then not
/// bound again (Linux refuses the second bind).
pub async fn bind_listeners(
    loopback: SocketAddr,
    extra: &[SocketAddr],
) -> Result<Vec<TcpListener>> {
    let mut listeners = Vec::with_capacity(extra.len() + 1);
    for &addr in extra {
        let l = TcpListener::bind(addr).await.with_context(|| {
            format!("binding the RFB server to {addr} (is that address on this machine, and the VPN up?)")
        })?;
        listeners.push(l);
    }
    let covered = extra.iter().any(|a| {
        a.port() == loopback.port() && (a.ip().is_unspecified() || a.ip() == loopback.ip())
    });
    match TcpListener::bind(loopback).await {
        Ok(l) => listeners.push(l),
        Err(e) if covered && e.kind() == std::io::ErrorKind::AddrInUse => {}
        Err(e) => {
            return Err(e).with_context(|| format!("binding the RFB server to {loopback}"));
        }
    }
    Ok(listeners)
}

/// Accepts viewers until `shutdown` resolves, then ends every session (running each
/// session's teardown: input release, HP stop, output restore) before returning.
pub async fn serve(
    listen: SocketAddr,
    cfg: Arc<Config>,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<()> {
    let listener = TcpListener::bind(listen).await?;
    serve_on(vec![listener], cfg, shutdown).await
}

pub async fn serve_on(
    listeners: Vec<TcpListener>,
    cfg: Arc<Config>,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<()> {
    let (conn_tx, mut conns) = tokio::sync::mpsc::channel(8);
    let mut acceptors = tokio::task::JoinSet::new();
    for listener in listeners {
        if let Ok(addr) = listener.local_addr() {
            info!(listen = %addr, "listening");
        }
        let tx = conn_tx.clone();
        acceptors.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok(c) => {
                        if tx.send(c).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("accept failed: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
        });
    }
    drop(conn_tx);
    let mut sessions = tokio::task::JoinSet::new();
    let mut next_id: SessionId = 1;
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            c = conns.recv() => match c {
                Some(c) => c,
                None => break,
            },
            _ = &mut shutdown => break,
            Some(_) = sessions.join_next(), if !sessions.is_empty() => continue,
        };
        let id = next_id;
        next_id += 1;
        let cfg = cfg.clone();
        // A panic ends only this task; Session's Drop still restores shared state.
        sessions.spawn(
            async move {
                info!("connection accepted");
                match session::run(stream, cfg, id).await {
                    Ok(()) => info!("connection closed"),
                    Err(e) => warn!("connection ended: {e:#}"),
                }
            }
            .instrument(info_span!("conn", %peer, session = id)),
        );
    }
    acceptors.abort_all();
    info!(sessions = sessions.len(), "shutting down");
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    info!("shutdown complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoHp;
    impl media::HpBackend for NoHp {
        fn ports(&self) -> media::MediaPorts {
            media::MediaPorts::default()
        }
        fn configure(
            &self,
            _: SessionId,
            _: SocketAddr,
            _: media::MediaStreamConfig,
        ) -> Result<Option<media::MediaAnswer>> {
            anyhow::bail!("stub")
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    async fn greeting(addr: SocketAddr) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut v = vec![0; 12];
        s.read_exact(&mut v).await.unwrap();
        v
    }

    #[tokio::test]
    async fn serves_on_every_listen_address() {
        let port = free_port();
        let lo: SocketAddr = ([127, 0, 0, 1], port).into();
        let other: SocketAddr = ([127, 0, 0, 2], port).into();
        let listeners = bind_listeners(lo, &[other]).await.unwrap();
        assert_eq!(listeners.len(), 2);
        let auth = AuthConfig {
            dh: Some(Arc::new(crate::auth::StaticPassword::new("wes", "pw"))),
            srp: None,
        };
        let cfg = Arc::new(Config::new("t", 10, 10, auth));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_on(listeners, cfg, async {
            let _ = stopped.await;
        }));
        assert_eq!(greeting(lo).await, b"RFB 003.889\n");
        assert_eq!(greeting(other).await, b"RFB 003.889\n");
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn wildcard_on_the_same_port_covers_loopback() {
        let port = free_port();
        let lo: SocketAddr = ([127, 0, 0, 1], port).into();
        let any: SocketAddr = ([0, 0, 0, 0], port).into();
        assert_eq!(bind_listeners(lo, &[any]).await.unwrap().len(), 1);
        assert_eq!(bind_listeners(lo, &[lo]).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_address_not_on_this_machine_is_an_error() {
        let lo: SocketAddr = ([127, 0, 0, 1], free_port()).into();
        // TEST-NET-1 is never assigned to a local interface.
        let err = bind_listeners(lo, &[([192, 0, 2, 1], 5900).into()])
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("192.0.2.1:5900"), "{err:#}");
    }

    #[test]
    fn bitmap_only_advertises_configured_features() {
        let mut cfg = Config::new("t", 10, 10, AuthConfig::default());
        assert_eq!(
            cfg.server_cmds(std::net::Ipv4Addr::LOCALHOST.into()),
            [0, 2, 3, 4, 5, 6, 9, 23, 33]
        );
        cfg.hp = Some(Arc::new(NoHp));
        cfg.stream_encryption = true;
        assert_eq!(
            cfg.server_cmds(std::net::Ipv4Addr::LOCALHOST.into()),
            [0, 2, 3, 4, 5, 6, 9, 18, 23, 28, 29, 33]
        );
        cfg.clipboard_backend = Some(Arc::new(crate::clipboard::MemoryBackend::default()));
        assert_eq!(
            cfg.server_cmds(std::net::Ipv4Addr::LOCALHOST.into()),
            [0, 2, 3, 4, 5, 6, 9, 11, 18, 21, 23, 28, 29, 31, 33]
        );
    }
}
