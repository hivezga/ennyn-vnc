# Ennyn-vnc

Control a Wayland Linux desktop from a Mac with the built-in Screen Sharing app. Nothing is
installed on the Mac.

Ennyn-vnc is one server with two parts:

- an RFB server speaking Apple's dialect of the protocol, bound to loopback only;
- its own SSH listener on port 5922 that allows a forward to that RFB server and nothing
  else, so openssh-server is not needed.

The Mac reaches the desktop through `ssh -L`. A generated double-click script does that and
opens Screen Sharing.

**Status: early.** The server, tunnel, screen capture and pointer have been run on Hyprland
0.57. A first session from a real Mac worked: login, picture, pointer and clipboard in both
directions. [docs/TESTING.md](docs/TESTING.md) lists what is and is not verified.

## Requirements

- Linux with Hyprland 0.56 or newer (other compositors are untested).
- Rust 1.89 or newer to build.
- A Mac with macOS 26 and an SSH key. Tested client: Screen Sharing 6.1 on macOS 26.7.2.

## Set up the Linux machine

Get the binary: download the archive for your CPU from the
[releases page](https://github.com/hivezga/ennyn-vnc/releases) and copy `ennyn-vnc` to
`~/.local/bin`, or build it from a checkout with `cargo install --path . --root ~/.local`
(needs the `libgbm` development package). The service file in `contrib/` expects it there.
Then:

```sh
ennyn-vnc passwd                # the name and password Screen Sharing will ask for
```

Add the Mac's SSH public key (the line from `~/.ssh/id_ed25519.pub` on the Mac, or
whichever key you use) to `~/.config/ennyn-vnc/authorized_keys`, one key per line. Lines
with options such as `command=` are ignored.

Open the SSH port in your firewall, for example `sudo ufw allow 5922/tcp`, then run:

```sh
ennyn-vnc serve
```

`ennyn-vnc check` prints what `serve` will use. To start the server with your session, see
`contrib/ennyn-vnc.service`.

## Connect from the Mac

On the Linux machine, write the launcher, giving the address the Mac uses to reach it:

```sh
ennyn-vnc launcher --host desk.local
```

Copy `ennyn-connect.command` to the Mac and double-click it. It opens the tunnel, starts
Screen Sharing, and closes the tunnel when you quit Screen Sharing. Screen Sharing asks for
the name and password you set with `ennyn-vnc passwd`.

- If your key on the Mac is not one ssh tries by default, add `--ssh-key ~/.ssh/that_key`
  to the `launcher` command, or edit the `SSH_KEY` line in the script.
- The script pins the server's host key, so there is no "authenticity of host" question. If
  you regenerate the host key, write the launcher again.
- If macOS refuses to run the file, run `chmod +x ennyn-connect.command` once in Terminal.

Without the script:

```sh
ssh -N -p 5922 -L 5901:localhost:5900 ennyn@desk.local
open vnc://localhost:5901
```

The user name before `@` is ignored; the key is what counts.

## Settings

`~/.config/ennyn-vnc/config.toml`. Every key is optional.

```toml
output = "DP-3"            # monitor to share; default: the only one, or the focused one
name = "desk"              # shown in the Screen Sharing title; default: host name
rfb_port = 5900            # loopback port of the RFB server
ssh_listen = "[::]:5922"   # SSH listener address (this default takes IPv4 and IPv6)
input = true               # let the viewer type and click
clipboard = true           # share the clipboard

[keyboard]
layout = "us"              # must be the Mac's keyboard layout, as an XKB name
variant = ""
```

The Mac sends key positions, not characters, so `layout` has to name the Mac's layout
(`latam`, `es`, `de`, ...) for accents and symbols to come out right. On the remote
desktop, ⌘ acts as Super and ⌥ as Alt.

Other files in the same directory: `passwd` (name and Argon2id hash), `authorized_keys`,
`ssh_host_ed25519_key`. `passwd` and `authorized_keys` are re-read at each login, so
changes need no restart.

Set `ENNYN_LOG=debug` for detailed logs.

## Security

- The RFB server listens on 127.0.0.1 only. There is no Bonjour advertisement.
- The SSH listener accepts public keys only, and a logged-in client can open a forward to
  the RFB port and nothing else: no shell, commands, SFTP, agent, or other forwards.
- The only key exchange offered is `mlkem768x25519-sha256` (post-quantum hybrid). macOS's
  ssh would otherwise choose a classical exchange. Host and user keys are Ed25519, so
  authentication is not post-quantum.
- Screen Sharing rejects servers without a login, so there is a second prompt after SSH.
  That login (Apple's type 30) protects the password only with an unauthenticated
  Diffie-Hellman exchange and AES-128-ECB; treat the SSH tunnel as the security boundary. Any local user on
  the Linux machine can reach the RFB port and try passwords (one guess a second per
  connection, two checks at a time).
- Anyone who logs in controls your desktop session as you.

## Known limits

- One monitor is shared, at its own resolution. Resizing the Screen Sharing window does
  not change the remote resolution.
- The pointer is always the cursor theme's arrow; it does not change shape over text or
  links.
- No sound, and no "high performance" mode.
- The first, idle connection Screen Sharing makes while its password prompt is open is
  dropped after 15 minutes.

## Credits and licence

Apache-2.0. The protocol, input, clipboard and capture code comes from
[wayshare](https://github.com/wesleygrimes/wayshare), also Apache-2.0; see
[NOTICE](NOTICE) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
