//! The SSH listener: public-key login, and nothing but a forward to the RFB port.
//!
//! It exists so a Mac can reach the loopback-only RFB server with `ssh -L` without
//! openssh-server being installed. A logged-in client can open `direct-tcpip` channels to
//! the RFB port on loopback and do nothing else: no shell, exec, subsystem, agent, X11,
//! remote forwarding or other forwarding targets.

use std::borrow::Cow;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::VerifiedPublicKey;
use russh::server::{Auth, ChannelOpenHandle, Handler, Msg, PublicKeyOffer, Server, Session};
use russh::{Channel, ChannelOpenFailure, MethodKind, MethodSet, Preferred, kex};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info, warn};

/// Only post-quantum hybrid exchanges. macOS's ssh lists `ecdh-sha2-nistp256` ahead of
/// ML-KEM and the client's order wins, so offering anything classical would let it be
/// chosen. The other two names are protocol extensions, not exchanges.
pub const KEX: &[kex::Name] = &[
    kex::MLKEM768X25519_SHA256,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

/// Hosts a client may name for the forward. All mean this machine's loopback.
const LOOPBACK_NAMES: &[&str] = &["localhost", "127.0.0.1", "::1"];

pub struct SshServer {
    pub listen: SocketAddr,
    pub rfb_port: u16,
    pub host_key: PrivateKey,
    pub authorized_keys: PathBuf,
}

/// Loads the host key, creating an Ed25519 key on first run.
pub fn load_or_create_host_key(path: &Path) -> Result<PrivateKey> {
    if path.exists() {
        return russh::keys::load_secret_key(path, None)
            .with_context(|| format!("reading host key {}", path.display()));
    }
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .context("generating the host key")?;
    let pem = key
        .to_openssh(LineEnding::LF)
        .context("encoding the host key")?;
    crate::config::write_private(path, pem.as_bytes())?;
    info!(path = %path.display(), "generated SSH host key");
    Ok(key)
}

/// SHA-256 fingerprint as `ssh-keygen -l` prints it.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

/// Public keys from an `authorized_keys` file. Lines that are not a bare
/// `type base64 [comment]` key (for example ones with options) are skipped with a warning:
/// options would be silently unenforced otherwise.
pub fn read_authorized_keys(path: &Path) -> Vec<PublicKey> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            warn!(path = %path.display(), "cannot read authorized keys: {e}");
            return Vec::new();
        }
    };
    let mut keys = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match PublicKey::from_openssh(line) {
            Ok(k) => keys.push(k),
            Err(e) => warn!(path = %path.display(), line = i + 1, "skipping key: {e}"),
        }
    }
    keys
}

/// The IPv4 address to use instead when binding the IPv6 wildcard failed because the
/// machine has no IPv6 (booted with `ipv6.disable=1`, for example). Only the default
/// `[::]` falls back; an explicitly chosen IPv6 address is left to fail.
pub fn ipv4_fallback(addr: SocketAddr, err: &std::io::Error) -> Option<SocketAddr> {
    const EAFNOSUPPORT: i32 = 97;
    let unsupported = err.raw_os_error() == Some(EAFNOSUPPORT)
        || err.kind() == std::io::ErrorKind::AddrNotAvailable;
    (unsupported && addr.ip() == std::net::Ipv6Addr::UNSPECIFIED)
        .then(|| SocketAddr::from(([0, 0, 0, 0], addr.port())))
}

/// Whether a forward request names the RFB server and nothing else.
pub fn forward_allowed(host: &str, port: u32, rfb_port: u16) -> bool {
    port == u32::from(rfb_port) && LOOPBACK_NAMES.iter().any(|n| host.eq_ignore_ascii_case(n))
}

impl SshServer {
    fn config(&self) -> russh::server::Config {
        russh::server::Config {
            methods: MethodSet::from(&[MethodKind::PublicKey][..]),
            keys: vec![self.host_key.clone()],
            preferred: Preferred {
                kex: Cow::Borrowed(KEX),
                ..Preferred::default()
            },
            auth_rejection_time: Duration::from_secs(1),
            auth_rejection_time_initial: Some(Duration::ZERO),
            max_auth_attempts: 6,
            // A quiet desktop sends nothing for long stretches; keepalives, not an idle
            // timer, decide when a client is gone.
            inactivity_timeout: None,
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 4,
            nodelay: true,
            ..Default::default()
        }
    }

    /// Accepts clients until `shutdown` resolves.
    pub async fn run(self, shutdown: impl Future<Output = ()>) -> Result<()> {
        let listener = match TcpListener::bind(self.listen).await {
            Ok(l) => l,
            Err(e) => match ipv4_fallback(self.listen, &e) {
                Some(v4) => {
                    warn!(
                        "cannot listen on {} ({e}); IPv6 seems to be off, using {v4}",
                        self.listen
                    );
                    TcpListener::bind(v4)
                        .await
                        .with_context(|| format!("binding the SSH listener to {v4}"))?
                }
                None => {
                    return Err(e)
                        .with_context(|| format!("binding the SSH listener to {}", self.listen));
                }
            },
        };
        self.run_on(listener, shutdown).await
    }

    pub async fn run_on(
        self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        info!(
            listen = %listener.local_addr()?,
            host_key = %fingerprint(self.host_key.public_key()),
            "SSH listener ready"
        );
        let config = Arc::new(self.config());
        let mut clients = Clients {
            rfb_port: self.rfb_port,
            authorized_keys: self.authorized_keys.clone(),
        };
        let running = clients.run_on_socket(config, &listener);
        let handle = running.handle();
        tokio::pin!(shutdown);
        tokio::select! {
            r = running => r.context("SSH listener"),
            _ = &mut shutdown => {
                handle.shutdown("server shutting down".into());
                Ok(())
            }
        }
    }
}

struct Clients {
    rfb_port: u16,
    authorized_keys: PathBuf,
}

impl Server for Clients {
    type Handler = Client;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Client {
        debug!(?peer, "SSH connection");
        Client {
            peer,
            rfb_port: self.rfb_port,
            authorized_keys: self.authorized_keys.clone(),
        }
    }

    fn handle_session_error(&mut self, error: russh::Error) {
        // Scanners and failed negotiations land here; they are not our errors.
        debug!("SSH session ended: {error}");
    }
}

struct Client {
    peer: Option<SocketAddr>,
    rfb_port: u16,
    authorized_keys: PathBuf,
}

impl Client {
    /// The file is read on every attempt, so adding or removing a key needs no restart.
    fn is_authorized(&self, key: &PublicKey) -> bool {
        read_authorized_keys(&self.authorized_keys)
            .iter()
            .any(|k| k.key_data() == key.key_data())
    }
}

impl Handler for Client {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(if self.is_authorized(offer.public_key) {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if self.is_authorized(key.public_key) {
            info!(peer = ?self.peer, user, key = %fingerprint(key.public_key), "SSH login");
            Ok(Auth::Accept)
        } else {
            info!(peer = ?self.peer, user, key = %fingerprint(key.public_key), "SSH key not authorized");
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        debug!(peer = ?self.peer, "refused a session channel (no shell or commands here)");
        reply
            .reject(ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !forward_allowed(host_to_connect, port_to_connect, self.rfb_port) {
            warn!(
                peer = ?self.peer,
                target = %format!("{host_to_connect}:{port_to_connect}"),
                "refused a forward (only localhost:{} is allowed)",
                self.rfb_port
            );
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        let mut rfb = match TcpStream::connect(("127.0.0.1", self.rfb_port)).await {
            Ok(s) => s,
            Err(e) => {
                warn!(
                    "the RFB server on port {} is not answering: {e}",
                    self.rfb_port
                );
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            }
        };
        let _ = rfb.set_nodelay(true);
        reply.accept().await;
        debug!(peer = ?self.peer, "forward opened");
        tokio::spawn(async move {
            let mut stream = channel.into_stream();
            let r = tokio::io::copy_bidirectional(&mut stream, &mut rfb).await;
            debug!("forward closed: {r:?}");
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rfb_port_on_loopback_may_be_forwarded() {
        assert!(forward_allowed("localhost", 5900, 5900));
        assert!(forward_allowed("LOCALHOST", 5900, 5900));
        assert!(forward_allowed("127.0.0.1", 5900, 5900));
        assert!(forward_allowed("::1", 5900, 5900));
        assert!(!forward_allowed("localhost", 22, 5900));
        assert!(!forward_allowed("localhost", 5901, 5900));
        assert!(!forward_allowed("192.168.1.1", 5900, 5900));
        assert!(!forward_allowed("example.com", 5900, 5900));
        assert!(!forward_allowed("127.0.0.2", 5900, 5900));
        assert!(!forward_allowed("localhost", 5900 + 65536, 5900));
        assert!(!forward_allowed("", 5900, 5900));
    }

    #[test]
    fn falls_back_to_ipv4_only_for_the_ipv6_wildcard() {
        use std::io::{Error, ErrorKind};
        let wildcard: SocketAddr = "[::]:5922".parse().unwrap();
        let no_v6 = Error::from_raw_os_error(97);
        assert_eq!(
            ipv4_fallback(wildcard, &no_v6),
            Some("0.0.0.0:5922".parse().unwrap())
        );
        assert_eq!(
            ipv4_fallback(wildcard, &Error::from(ErrorKind::AddrNotAvailable)),
            Some("0.0.0.0:5922".parse().unwrap())
        );
        // A port in use is a real error, not a missing IPv6 stack.
        assert_eq!(
            ipv4_fallback(wildcard, &Error::from(ErrorKind::AddrInUse)),
            None
        );
        // An address the user chose is not second-guessed.
        assert_eq!(ipv4_fallback("[::1]:5922".parse().unwrap(), &no_v6), None);
        assert_eq!(ipv4_fallback("0.0.0.0:5922".parse().unwrap(), &no_v6), None);
    }

    #[test]
    fn offers_no_classical_key_exchange() {
        let names: Vec<&str> = KEX.iter().map(|k| k.as_ref()).collect();
        let exchanges: Vec<&&str> = names
            .iter()
            .filter(|n| !n.starts_with("ext-info") && !n.starts_with("kex-strict"))
            .collect();
        assert_eq!(exchanges, [&"mlkem768x25519-sha256"]);
    }

    #[test]
    fn authorized_keys_skips_comments_and_option_lines() {
        let dir = std::env::temp_dir().join(format!("ennyn-ssh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let line = key.public_key().to_openssh().unwrap();
        let path = dir.join("authorized_keys");
        std::fs::write(
            &path,
            format!("# a comment\n\n{line} mac\ncommand=\"/bin/true\" {line}\nnot a key\n"),
        )
        .unwrap();
        let keys = read_authorized_keys(&path);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key_data(), key.public_key().key_data());
        assert!(read_authorized_keys(&dir.join("missing")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
