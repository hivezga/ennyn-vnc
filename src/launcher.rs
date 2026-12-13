//! The Mac side: a double-click `.command` script that opens the tunnel, starts Screen
//! Sharing on it and closes the tunnel when Screen Sharing quits.
//!
//! It follows `tests/fixtures/macos-findings/probe/connect.command`, which was run on
//! macOS 26.7.2, with three changes: the local port is picked at random (a fixed port makes
//! Screen Sharing reuse a stale window for the same address), the server's host key can be
//! pinned in the script so there is no trust-on-first-use prompt, and the SSH user name is
//! fixed because the listener ignores it.

use anyhow::{Result, ensure};

/// Characters allowed in the host: enough for names, IPv4 and IPv6, and nothing a shell
/// would interpret.
fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
}

/// `host_key` is the server's public key line (`ssh-ed25519 AAAA...`); when given, the
/// script accepts that key only.
pub fn script(
    host: &str,
    ssh_port: u16,
    rfb_port: u16,
    host_key: Option<&str>,
    ssh_key: Option<&str>,
) -> Result<String> {
    let ssh_key = match ssh_key {
        Some(path) => {
            let (home, rest) = match path.strip_prefix("~/") {
                Some(rest) => ("$HOME/", rest),
                None => ("", path),
            };
            ensure!(
                !rest.is_empty()
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/')),
                "key path {path:?} may only use letters, digits, '.', '-', '_', '/' and a leading ~/"
            );
            format!("{home}{rest}")
        }
        None => String::new(),
    };
    ensure!(
        host_ok(host),
        "host {host:?} must be a host name or IP address"
    );
    let known = match host_key {
        Some(key) => {
            let mut parts = key.split_whitespace();
            let (Some(kind), Some(blob)) = (parts.next(), parts.next()) else {
                anyhow::bail!("malformed host key");
            };
            ensure!(
                kind.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '@' | '.'))
                    && blob
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')),
                "malformed host key"
            );
            format!("[{host}]:{ssh_port} {kind} {blob}")
        }
        None => String::new(),
    };
    Ok(TEMPLATE
        .replace("@HOST@", host)
        .replace("@SSH_PORT@", &ssh_port.to_string())
        .replace("@RFB_PORT@", &rfb_port.to_string())
        .replace("@KNOWN_HOST@", &known)
        .replace("@SSH_KEY@", &ssh_key))
}

const TEMPLATE: &str = r#"#!/bin/bash
# Ennyn-vnc: double-click to open a Screen Sharing session through an SSH tunnel.
# Opens the tunnel, waits until the local port answers, opens Screen Sharing on it, and
# closes the tunnel when Screen Sharing quits. Written by `ennyn-vnc launcher`.

HOST="${ENNYN_HOST:-@HOST@}"      # the Linux machine
SSH_PORT="@SSH_PORT@"             # Ennyn-vnc's SSH listener
RFB_PORT="@RFB_PORT@"             # the RFB server on the Linux machine's loopback
SSH_KEY="${ENNYN_SSH_KEY:-@SSH_KEY@}"   # private key file on this Mac; empty means your usual keys
KNOWN_HOST="@KNOWN_HOST@"         # the server's host key; empty means ask on first use

set -u
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ennyn.XXXXXX")" || exit 1
SOCK="$WORK/ctl"

cleanup() {
  ssh -S "$SOCK" -O exit "ennyn@$HOST" 2>/dev/null
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

# A new local port each time: Screen Sharing reuses an old window for an address it has
# seen, even one stuck on "Reconnecting...".
LOCAL_PORT=""
for _ in $(seq 1 50); do
  p=$((59000 + RANDOM % 1000))
  if ! nc -z localhost "$p" 2>/dev/null; then LOCAL_PORT="$p"; break; fi
done
[ -n "$LOCAL_PORT" ] || { echo "No free local port found." >&2; exit 1; }

OPTS=()
[ -n "$SSH_KEY" ] && OPTS+=(-i "$SSH_KEY" -o IdentitiesOnly=yes)
if [ -n "$KNOWN_HOST" ]; then
  printf '%s\n' "$KNOWN_HOST" > "$WORK/known_hosts"
  OPTS+=(-o "UserKnownHostsFile=$WORK/known_hosts" -o StrictHostKeyChecking=yes)
fi

echo "Opening SSH tunnel localhost:$LOCAL_PORT -> $HOST:$SSH_PORT -> localhost:$RFB_PORT ..."
# -f goes to the background only after authentication, so a key passphrase prompt still
# appears in this window.
# KexAlgorithms: macOS's ssh prefers ecdh-sha2-nistp256 by default. "^" puts the
# post-quantum hybrid first; the Ennyn-vnc listener accepts nothing else anyway.
ssh -f -N -M -S "$SOCK" -p "$SSH_PORT" ${OPTS[@]+"${OPTS[@]}"} \
    -o KexAlgorithms=^mlkem768x25519-sha256 \
    -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 \
    -L "$LOCAL_PORT:localhost:$RFB_PORT" "ennyn@$HOST" || { echo "SSH failed." >&2; exit 1; }

for _ in $(seq 1 50); do
  nc -z localhost "$LOCAL_PORT" 2>/dev/null && break
  sleep 0.2
done
nc -z localhost "$LOCAL_PORT" 2>/dev/null || { echo "Tunnel port never answered." >&2; exit 1; }

echo "Tunnel is up. Opening Screen Sharing ..."
# Plain `open`, not `open -g`: a background open leaves the credential prompt hidden.
open "vnc://localhost:$LOCAL_PORT"

# Wait for Screen Sharing to start, then until it quits.
for _ in $(seq 1 50); do pgrep -xq "Screen Sharing" && break; sleep 0.2; done
while pgrep -xq "Screen Sharing"; do sleep 1; done
echo "Screen Sharing quit; closing tunnel."
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_the_template() {
        let s = script(
            "desk.local",
            5922,
            5900,
            Some("ssh-ed25519 AAAAC3Nz+/= comment"),
            Some("~/.ssh/ennyn_test"),
        )
        .unwrap();
        assert!(s.contains("HOST=\"${ENNYN_HOST:-desk.local}\""));
        assert!(s.contains("KNOWN_HOST=\"[desk.local]:5922 ssh-ed25519 AAAAC3Nz+/=\""));
        assert!(s.contains("SSH_KEY=\"${ENNYN_SSH_KEY:-$HOME/.ssh/ennyn_test}\""));
        assert!(!s.contains('@') || !s.contains("@HOST@"));
        for left in [
            "@HOST@",
            "@SSH_PORT@",
            "@RFB_PORT@",
            "@KNOWN_HOST@",
            "@SSH_KEY@",
        ] {
            assert!(!s.contains(left), "{left} left in the script");
        }
        let s = script("192.168.1.20", 5922, 5900, None, None).unwrap();
        assert!(s.contains("KNOWN_HOST=\"\""));
        assert!(s.contains("SSH_KEY=\"${ENNYN_SSH_KEY:-}\""));
    }

    #[test]
    fn refuses_hosts_and_keys_a_shell_would_interpret() {
        for bad in [
            "",
            "a b",
            "$(reboot)",
            "a;b",
            "-oProxyCommand=x",
            "a\"b",
            "a`b`",
        ] {
            assert!(script(bad, 5922, 5900, None, None).is_err(), "{bad:?}");
        }
        assert!(script("h", 5922, 5900, Some("ssh-ed25519 AAAA\"$(x)"), None).is_err());
        assert!(script("h", 5922, 5900, Some("ssh-ed25519"), None).is_err());
        assert!(script("fe80::1", 5922, 5900, None, None).is_ok());
        for bad in ["", "~/", "a b", "$(x)", "~/.ssh/k;x", "a\"b"] {
            assert!(script("h", 5922, 5900, None, Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn generated_script_is_valid_bash() {
        let s = script(
            "desk.local",
            5922,
            5900,
            Some("ssh-ed25519 AAAA"),
            Some("~/.ssh/k"),
        )
        .unwrap();
        let path = std::env::temp_dir().join(format!("ennyn-launcher-{}.sh", std::process::id()));
        std::fs::write(&path, s).unwrap();
        let ok = std::process::Command::new("bash")
            .arg("-n")
            .arg(&path)
            .status()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(ok.success());
    }
}
