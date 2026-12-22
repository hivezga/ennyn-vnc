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
  - KDE Plasma 6 (tested with Plasma 6.6);
  - Sway (tested with Sway 1.11, headless) or niri (not yet tested on a real session).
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

Install it, then run `ennyn-vnc setup` once as the user whose desktop is shared.

- **Ubuntu, Debian:** download `ennyn-vnc_*.deb` from the
  [releases page](https://github.com/hivezga/ennyn-vnc/releases), then
  `sudo apt install ./ennyn-vnc_*.deb`.
- **Arch:** `makepkg -si` in `contrib/arch`.
- **Anything else:** download the archive for your CPU from the releases page, unpack it
  and run `sh install.sh` in it. It puts `ennyn-vnc` and `ennyn-vnc-tray` in `~/.local/bin`
  and adds "Ennyn-vnc" to the app menu, without root. Or build from a checkout with
  `cargo install --path . --root ~/.local` (needs clang and the development packages for
  libgbm, PipeWire, GTK 4 and libadwaita; `--no-default-features` leaves out the tray);
  `setup` then adds the app menu entry.

```sh
ennyn-vnc setup
```

`setup` asks for the password Screen Sharing will use, asks whether to allow direct
connections, installs a user service that starts with your desktop session, installs the
tray icon, and offers to open the firewall (ufw or firewalld) to the networks this machine
is on, which asks for your password through polkit. On GNOME
it offers to stop the screen from blanking and locking. `--direct` and
`--key mac_key.pub` answer two of the questions on the command line, and `--yes` takes the
defaults for the rest.

The tray icon shows whether the server runs, who is connected and who is waiting for
approval, lets you switch the shared monitor, and opens the settings window ("Ennyn-vnc"
in the app menu does too). On GNOME the tray needs the AppIndicator extension, which
Ubuntu includes; on Hyprland, a bar with a tray such as Waybar.

The settings window alone is enough to set a machine up: set the password, turn on direct
connections, press Open under Firewall if a firewall is on, and Save. Save starts the
server and has it (and the tray icon) start with each session; later saves restart it
when no viewer is connected or waiting for approval. A service unit you edited is kept, and
a server you started by hand is yours to restart.

To do it by hand instead: `ennyn-vnc passwd` sets the password, the Mac's SSH public key
goes in `~/.config/ennyn-vnc/authorized_keys` (one per line; lines with options such as
`command=` are ignored), `ennyn-vnc serve` runs the server, and
`contrib/ennyn-vnc.service` starts it with the session. `ennyn-vnc check` prints what
`serve` will use: the desktop it found, the monitors and the one it will share.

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

- The login protects the password. Without `encrypt = true`, the picture, your keystrokes
  (including passwords you type on the remote desktop) and the clipboard cross the network
  unencrypted. `encrypt = true` encrypts them against someone listening, but the login
  behind it does not prove the server's identity, so it does not stop someone who can
  intercept and relay the connection; a VPN or the SSH tunnel does.
- `ennyn-vnc firewall` shows whether ufw or firewalld lets the Mac in; `ennyn-vnc firewall
  open` allows Ennyn-vnc's ports from the networks this machine is on (private, VPN and
  unique-local ranges, never anywhere), and `ennyn-vnc firewall close` removes every rule
  for those ports and any that `open` added for earlier settings. Both ask for your password. The tray's settings window has the same
  buttons.
- Use a long password: wrong guesses are slowed to about one a second in total, but that
  is all that stands between the network and your desktop.
- If an address is not on the machine yet (a VPN that comes up after login), `serve`
  fails to start; the systemd unit retries every 5 seconds. Using `0.0.0.0` avoids this.
- The SSH listener keeps running; with no `authorized_keys` it lets nobody in. Pass
  `--no-ssh` to `serve` to turn it off.

## While it runs

```sh
ennyn-vnc status            # monitors, the shared one, and who is connected
ennyn-vnc output DP-3       # share another monitor now, connected viewers included
ennyn-vnc output auto       # back to the focused monitor at each connection
ennyn-vnc disconnect        # disconnect everyone (or give the id from `status`)
ennyn-vnc approve 3         # with `approve = true`: let waiting viewer 3 in
ennyn-vnc approve 3 --view-only
ennyn-vnc deny 3
```

With `approve = true`, a correct password is not enough: a notification asks the person
at this computer to Allow, allow View only, or Deny. No answer within a minute counts as
Deny, and the Mac shows a failed login. The notification needs a notification service
that shows buttons (GNOME, KDE, mako, dunst and swaync do); `ennyn-vnc approve` and the
tray work without one.

These talk to the running server through a socket in `$XDG_RUNTIME_DIR/ennyn-vnc`, which
only you can open. `output` lasts until the server restarts; for good, set `output` in
`config.toml`.

## Settings

`~/.config/ennyn-vnc/config.toml`. Every key is optional.

```toml
desktop = "gnome"          # hyprland, gnome, kde, sway or niri; default: detected
output = "DP-3"            # monitor to share; default: the only one, or the one focused
                           # when each viewer connects (GNOME: the primary one).
                           # `ennyn-vnc check` lists the names
name = "desk"              # shown in the Screen Sharing title; default: host name
virtual_display = "1920x1080"  # give each viewer a display of its own this size,
                           # instead of a monitor (a machine with no monitor, say);
                           # default: off
rfb_port = 5900            # loopback port of the RFB server
rfb_listen = []            # more RFB addresses for direct connections, LAN or VPN only
bonjour = true             # list a direct address in Finder (needs rfb_listen and Avahi)
encrypt = false            # encrypt the whole session, not just the password (AES-128
                           # records, as a Mac server does; checked with Screen Sharing 6.1)
ssh_listen = "[::]:5922"   # SSH listener address (this default takes IPv4 and IPv6)
lock_on_start = false      # lock the session when the server starts (once per boot), for
                           # automatic login; unlock it from the Mac (not on GNOME)
approve = false            # ask the person at this computer to allow each viewer
view_only = false          # viewers only watch: their keys, pointer and clipboard are ignored
input = true               # let the viewer type and click
clipboard = true           # share the clipboard

[keyboard]                 # Hyprland, Sway and niri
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

Set `ENNYN_LOG=debug` for detailed logs. `ENNYN_CAPTURE=wlr` or `ENNYN_CAPTURE=ext` forces
one Wayland capture protocol on Hyprland and Sway, if the compositor's other one misbehaves.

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
  nothing is encrypted unless `encrypt = true`. Any local user on the Linux machine, and with `rfb_listen` anyone
  who can reach that address, can try passwords: wrong ones are answered one at a time,
  a second apart, across all connections.
- Anyone who logs in controls your desktop session as you.

## After a reboot

Ennyn-vnc runs inside your desktop session, so it is not there at the login screen.
For a machine you reach only from the Mac:

1. Let the display manager log you in at boot. `ennyn-vnc setup` prints the lines for
   yours (SDDM, GDM, greetd, LightDM); they change system files, so you run them.
2. Set `lock_on_start = true`. The server locks the session as soon as it starts (once
   per boot), so the desk is not left open, and you unlock it by typing your password in
   Screen Sharing. The desktop needs a locker that answers logind's lock request: KDE has
   one; on Hyprland use hypridle with `lock_cmd = hyprlock`, on Sway swayidle with
   `lock 'swaylock'`.

GNOME cannot do this: it stops screen sharing while the screen is locked, so a locked
GNOME session is out of reach until someone unlocks it at the machine.

## Known limits

- Each viewer sees one monitor, at its own resolution (or a virtual display of a fixed
  size). Resizing the Screen Sharing window does not change the remote resolution.
- No file transfer yet.
- On Hyprland the pointer is always the cursor theme's arrow; it does not change shape
  over text or links. Hyprland 0.57's cursor capture comes back empty for the cursors it
  draws itself. GNOME and KDE send the real shape.
- No sound, and no "high performance" mode: Screen Sharing plays sound only in that mode,
  which works between Macs only.
- GNOME and KDE show their usual "screen is being shared" indicator during a session.
- The first, idle connection Screen Sharing makes while its password prompt is open is
  dropped after 15 minutes.

## Credits and licence

Apache-2.0. The protocol, input, clipboard and capture code comes from
[wayshare](https://github.com/wesleygrimes/wayshare), also Apache-2.0; see
[NOTICE](NOTICE) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
