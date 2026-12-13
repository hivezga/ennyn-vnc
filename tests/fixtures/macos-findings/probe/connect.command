#!/bin/bash
# Ennyn-vnc: double-click to open a Screen Sharing session through an SSH tunnel.
# Opens the tunnel in the background, waits until the local port answers, opens
# Screen Sharing on it, and closes the tunnel when Screen Sharing quits.
#
# Edit these, or export them before running:
SSH_TARGET="${ENNYN_SSH_TARGET:-user@linux-host}"   # user@host of the Linux machine
SSH_PORT="${ENNYN_SSH_PORT:-22}"                    # 5922 for Ennyn-vnc's own listener
REMOTE_VNC="${ENNYN_REMOTE_VNC:-localhost:5900}"    # where the RFB server listens on the host
LOCAL_PORT="${ENNYN_LOCAL_PORT:-5901}"
SSH_KEY="${ENNYN_SSH_KEY:-}"                           # optional private key file

set -u
SOCK="${TMPDIR:-/tmp}/ennyn-ssh-$$.sock"

cleanup() {
  ssh -S "$SOCK" -O exit "$SSH_TARGET" 2>/dev/null
  rm -f "$SOCK"
}
trap cleanup EXIT INT TERM

if nc -z localhost "$LOCAL_PORT" 2>/dev/null; then
  echo "Port $LOCAL_PORT is already in use; set ENNYN_LOCAL_PORT to another port." >&2
  exit 1
fi

echo "Opening SSH tunnel localhost:$LOCAL_PORT -> $SSH_TARGET -> $REMOTE_VNC ..."
# -f goes to the background only after authentication, so a password or key
# passphrase prompt still appears in this Terminal window.
#
# KexAlgorithms: macOS's ssh puts ecdh-sha2-nistp256 first in its default list, and the
# client's order wins, so without this the tunnel is NOT post-quantum even when the server
# prefers ML-KEM. "^" moves the hybrid ML-KEM exchange to the front and keeps the fallbacks.
KEY_OPTS=()
[ -n "$SSH_KEY" ] && KEY_OPTS=(-i "$SSH_KEY" -o IdentitiesOnly=yes)
ssh -f -N -M -S "$SOCK" -p "$SSH_PORT" ${KEY_OPTS[@]+"${KEY_OPTS[@]}"} \
    -o KexAlgorithms=^mlkem768x25519-sha256 \
    -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 \
    -L "$LOCAL_PORT:$REMOTE_VNC" "$SSH_TARGET" || { echo "SSH failed." >&2; exit 1; }

for _ in $(seq 1 50); do
  nc -z localhost "$LOCAL_PORT" 2>/dev/null && break
  sleep 0.2
done
nc -z localhost "$LOCAL_PORT" 2>/dev/null || { echo "Tunnel port never answered." >&2; exit 1; }

echo "Tunnel is up. Opening Screen Sharing ..."
open "vnc://localhost:$LOCAL_PORT"

# Wait for Screen Sharing to start, then until it quits.
for _ in $(seq 1 50); do pgrep -xq "Screen Sharing" && break; sleep 0.2; done
while pgrep -xq "Screen Sharing"; do sleep 1; done
echo "Screen Sharing quit; closing tunnel."
