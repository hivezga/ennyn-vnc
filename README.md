# Ennyn-vnc

Control a Wayland Linux desktop from a Mac with the built-in Screen Sharing app. Nothing is
installed on the Mac.

Ennyn-vnc is one server with two parts:

- an RFB server speaking Apple's dialect of the protocol, bound to loopback by default;
- its own SSH listener on port 5922 that allows a forward to that RFB server and nothing
  else, so openssh-server is not needed.

There are two ways in:

- **Through SSH** (default): the Mac reaches the desktop through `ssh -L`. A generated
  double-click script does that and opens Screen Sharing. Safe on any network.
- **Directly** on a LAN or VPN: with `rfb_listen` set, the machine shows up in Finder's
  Network list with a Share Screen button (or the Mac user types `vnc://desk.local` in
  Screen Sharing) and only the name and password are asked for. Only the password is protected on the wire, so use this on a network
  you trust or over a VPN such as WireGuard or Tailscale.

**Status: early.** A session from a real Mac has worked on Hyprland 0.57: login, picture,
pointer, typing and clipboard in both directions. GNOME 50 and KDE Plasma 6.6 (Ubuntu 26.04)
have been tested with a scripted client but not yet with a Mac.
[docs/TESTING.md](docs/TESTING.md) lists what is and is not verified.

## Requirements

- A Wayland session of one of these desktops:
  - Hyprland 0.56 or newer;
  - GNOME (tested with GNOME 50);
  - KDE Plasma 6 (tested with Plasma 6.6).
- PipeWire for GNOME and KDE (they deliver the screen through it).
- Rust 1.89 or newer to build.
- A Mac with macOS 26 (and an SSH key for the SSH way in). Tested client: Screen Sharing 6.1 on macOS 26.7.2.

Ennyn-vnc talks to each desktop the way that desktop's own remote-desktop tool does, so no
portal dialog asks for permission:

- On GNOME, it uses Mutter's remote-desktop and screen-cast services (as gnome-remote-desktop
  does).
- On KDE, it uses KWin's screencast and fake-input protocols (as krfb does). KWin offers them
  only to programs listed in a desktop file, so `serve` writes
  `~/.local/share/applications/ennyn-vnc.desktop` naming its own path.

## Set up the Linux machine

Get the binary: download the archive for your CPU from the
[releases page](https://github.com/hivezga/ennyn-vnc/releases) and copy `ennyn-vnc` to
`~/.local/bin`, or build it from a checkout with `cargo install --path . --root ~/.local`
(needs the `libgbm` and `libpipewire-0.3` development packages and clang). The service
file in `contrib/` expects it there. Then:

```sh
ennyn-vnc passwd                # the name and password Screen Sharing will ask for
```

For the SSH way in, add the Mac's SSH public key (the line from `~/.ssh/id_ed25519.pub` on the Mac, or
whichever key you use) to `~/.config/ennyn-vnc/authorized_keys`, one key per line. Lines
with options such as `command=` are ignored.

Open the SSH port in your firewall, for example `sudo ufw allow 5922/tcp`. For the direct
way in, see [Connect directly](#connect-directly-on-a-lan-or-vpn) instead. Then run:

```sh
ennyn-vnc serve
```

`ennyn-vnc check` prints what `serve` will use: the desktop it found, the monitors and the
one it will share. To start the server with your session, see `contrib/ennyn-vnc.service`.

On GNOME, to connect to an unattended machine, set Screen Blank to Never (Settings, Power)
and turn off Automatic Screen Lock (Settings, Privacy & Security, Screen Lock). Whenever
GNOME blanks or locks the screen it stops all screen sharing, and it refuses new sessions
until someone wakes or unlocks it at the machine. KDE keeps the session going at the lock
screen but shows it black; typing the password and Return unlocks it from the Mac.

## Connect from the Mac through SSH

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

## Connect directly on a LAN or VPN

Add the addresses the RFB server should also listen on to `config.toml`:

```toml
rfb_listen = ["[::]:5900"]          # every address of this machine, IPv4 and IPv6
# rfb_listen = ["100.101.102.103:5900"]   # or only the VPN address, e.g. Tailscale's
```

Restart the server and allow the port only from the network you trust, for example
`sudo ufw allow from 192.168.1.0/24 to any port 5900 proto tcp`, or
`sudo ufw allow in on tailscale0 to any port 5900 proto tcp`. Never forward this port from
your router to the internet.

On the Mac, the machine appears in Finder under Network, named as in the Screen Sharing
title (the `name` setting, else the host name). Select it and click Share Screen..., or open
Screen Sharing and connect to `vnc://desk.local` (or the machine's IP or VPN name). Enter
the name and password set with `ennyn-vnc passwd`. Nothing else is needed on the Mac: no
key, no script.

The Finder entry is a Bonjour record published through avahi-daemon, which Ubuntu, Fedora
and most desktops run by default. It reaches Macs on the same local network only, not over
most VPNs (there, type the address). If the firewall filters incoming UDP, allow mDNS:
`sudo ufw allow 5353/udp`. When a name is already taken, Avahi picks "desk #2". Set
`bonjour = false` to publish nothing.

- The login protects the password. The picture, your keystrokes (including passwords you
  type on the remote desktop) and the clipboard cross the network unencrypted. A VPN
  encrypts them; a home LAN does not.
- Use a long password: wrong guesses are slowed to about one a second in total, but that
  is all that stands between the network and your desktop.
- If an address is not on the machine yet (a VPN that comes up after login), `serve`
  fails to start; the systemd unit retries every 5 seconds. Using `0.0.0.0` avoids this.
- The SSH listener keeps running; with no `authorized_keys` it lets nobody in. Pass
  `--no-ssh` to `serve` to turn it off.

## Settings

`~/.config/ennyn-vnc/config.toml`. Every key is optional.

```toml
desktop = "gnome"          # hyprland, gnome or kde; default: detected
output = "DP-3"            # monitor to share; default: the only one, or the focused one
                           # (GNOME: the primary one). `ennyn-vnc check` lists the names
name = "desk"              # shown in the Screen Sharing title; default: host name
rfb_port = 5900            # loopback port of the RFB server
rfb_listen = []            # more RFB addresses for direct connections, LAN or VPN only
bonjour = true             # list a direct address in Finder (needs rfb_listen and Avahi)
ssh_listen = "[::]:5922"   # SSH listener address (this default takes IPv4 and IPv6)
input = true               # let the viewer type and click
clipboard = true           # share the clipboard

[keyboard]                 # Hyprland only
layout = "us"              # must be the Mac's keyboard layout, as an XKB name
variant = ""
```

The Mac sends key positions, not characters, so the Linux layout has to match the Mac's
(`latam`, `es`, `de`, ...) for accents and symbols to come out right. On Hyprland that is
`layout` above. GNOME and KDE use the desktop's own layout and ignore `[keyboard]`: set the
desktop's layout to the Mac's. On the remote desktop, ⌘ acts as Super and ⌥ as Alt.

Other files in the same directory: `passwd` (name and Argon2id hash), `authorized_keys`,
`ssh_host_ed25519_key`. `passwd` and `authorized_keys` are re-read at each login, so
changes need no restart.

Set `ENNYN_LOG=debug` for detailed logs.

## Security

- The RFB server listens on 127.0.0.1 only, unless `rfb_listen` adds addresses. Only
  those are advertised with Bonjour, and only to the local network; the SSH way in is
  never advertised.
- The SSH listener accepts public keys only, and a logged-in client can open a forward to
  the RFB port and nothing else: no shell, commands, SFTP, agent, or other forwards.
- The only key exchange offered is `mlkem768x25519-sha256` (post-quantum hybrid). macOS's
  ssh would otherwise choose a classical exchange. Host and user keys are Ed25519, so
  authentication is not post-quantum.
- Screen Sharing rejects servers without a login, so there is a second prompt after SSH.
  That login (Apple's type 30) protects the password only with an unauthenticated
  Diffie-Hellman exchange and AES-128-ECB; treat the SSH tunnel or the VPN as the security boundary. After login
  nothing is encrypted. Any local user on the Linux machine, and with `rfb_listen` anyone
  who can reach that address, can try passwords: wrong ones are answered one at a time,
  a second apart, across all connections.
- Anyone who logs in controls your desktop session as you.

## Known limits

- One monitor is shared, at its own resolution. Resizing the Screen Sharing window does
  not change the remote resolution.
- The pointer is always the cursor theme's arrow; it does not change shape over text or
  links.
- No sound, and no "high performance" mode.
- GNOME and KDE show their usual "screen is being shared" indicator during a session.
- The first, idle connection Screen Sharing makes while its password prompt is open is
  dropped after 15 minutes.

## Credits and licence

Apache-2.0. The protocol, input, clipboard and capture code comes from
[wayshare](https://github.com/wesleygrimes/wayshare), also Apache-2.0; see
[NOTICE](NOTICE) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
