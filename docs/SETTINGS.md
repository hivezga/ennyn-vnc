# Settings and commands

- [The settings window](#the-settings-window)
- [The tray icon](#the-tray-icon)
- [Commands](#commands)
- [The config file](#the-config-file)

## The settings window

Open **Ennyn-vnc** from the app menu, or **Settings...** in the tray menu. Nothing changes
until you press **Save**, except the password and the firewall buttons, which act at once.

Save restarts Ennyn-vnc when a setting needs it. If someone is connected or waiting to be let
in, it leaves them alone and offers a **Restart** button instead.

### Sharing

| Setting | What it does |
|---|---|
| **Name shown in Screen Sharing** | What the Mac calls this computer. Empty: its host name. |
| **Monitor** | Which one to share. **The focused one** is the one in use when a viewer connects (on GNOME, the primary one). Changes at once, also for people already connected. |
| **Virtual display for viewers** | A size such as `1920x1080` gives each viewer a separate, empty display of that size instead of a monitor. Handy for a computer with no monitor. Not available on niri. |

### Viewers

| Setting | What it does |
|---|---|
| **Allow control** | Viewers can type and use the mouse. |
| **Share the clipboard** | Copy on one side, paste on the other. |
| **Ask before each viewer connects** | The right password is not enough: a notification asks you to **Allow**, allow **View only**, or **Deny**. With no answer in a minute, the viewer is turned away and the Mac shows a failed login. |
| **View only** | Viewers watch, but can't type, click or paste. |

### Network and firewall

| Setting | What it does |
|---|---|
| **Allow direct connections** | Connect without SSH. See [Connect directly](CONNECT.md#directly). |
| **Show in Finder** | List this computer in Finder on Macs on the same network. |
| **Encrypt the whole session** | Encrypt the picture, typing and clipboard of direct connections too. See [Staying safe](CONNECT.md#staying-safe). |
| **Ports for the Mac** | **Open** lets the Mac through ufw or firewalld, only from the networks this computer is on. **Close** removes those rules again. Both ask for your Linux password. |

### Screen Sharing login

The name and password the Mac asks for. They belong to Ennyn-vnc and don't have to match your
Linux account. A new password works from the next login.

## The tray icon

| Screen in the icon | Meaning |
|---|---|
| empty | Ennyn-vnc is not running |
| grey | running, nobody connected |
| green | someone is connected |
| orange | someone is waiting for you to let them in |

The menu shows who is connected. From there you can let people in or turn them away,
disconnect them, switch the shared monitor, and start or restart Ennyn-vnc.

GNOME shows tray icons only with the AppIndicator extension, which Ubuntu includes. Hyprland
and Sway need a bar with a tray, such as Waybar. Everything also works without the icon.

## Commands

| Command | What it does |
|---|---|
| `ennyn-vnc setup` | Set up this computer, step by step |
| `ennyn-vnc status` | Show the monitors, who is connected and who is waiting |
| `ennyn-vnc check` | Show the settings, desktop, monitors and keys it would use |
| `ennyn-vnc passwd` | Set the name and password |
| `ennyn-vnc output DP-3` | Share another monitor now, until the next restart |
| `ennyn-vnc output auto` | Go back to the focused monitor |
| `ennyn-vnc disconnect` | Disconnect everyone, or one viewer: `disconnect 3` |
| `ennyn-vnc approve 3` | Let in waiting viewer 3; add `--view-only` to let them only watch |
| `ennyn-vnc deny 3` | Turn away waiting viewer 3 |
| `ennyn-vnc firewall` | Show whether the firewall lets the Mac in |
| `ennyn-vnc firewall open` | Open the firewall for the Mac; `close` undoes it |
| `ennyn-vnc launcher --host desk.local` | Create the script for [connecting through SSH](CONNECT.md#through-ssh) |
| `ennyn-vnc serve` | Run the server in this terminal |

`ennyn-vnc status` shows the numbers for `disconnect`, `approve` and `deny`. Add `--help` to
any command for all its options.

To restart Ennyn-vnc from a terminal:

```sh
systemctl --user restart ennyn-vnc
```

## The config file

The settings window writes `~/.config/ennyn-vnc/config.toml` and keeps your comments. You can
also edit it yourself, for a few settings the window doesn't have. Close the settings window
first, so it doesn't write over your changes, and restart Ennyn-vnc from the tray menu when
you're done.

Every line is optional. These are examples, with the default in the comment:

```toml
name = "desk"                  # default: the host name
output = "DP-3"                # monitor to share; default: the focused one
virtual_display = "1920x1080"  # default: off

input = true                   # let viewers type and click; default: true
clipboard = true               # default: true
approve = false                # ask before each viewer connects; default: false
view_only = false              # default: false

rfb_listen = ["[::]:5900"]     # direct connections; default: none
bonjour = true                 # show in Finder; default: true
encrypt = false                # encrypt direct connections fully; default: false

# Not in the settings window:
desktop = "gnome"              # hyprland, gnome, kde, sway or niri; default: detected
rfb_port = 5900                # port on this computer only; default: 5900
ssh_listen = "[::]:5922"       # SSH server; default: [::]:5922
lock_on_start = false          # lock the session when Ennyn-vnc first starts after a
                               # reboot (not on GNOME); default: false

[keyboard]                     # Hyprland, Sway and niri only
layout = "us"                  # the Mac's keyboard layout; default: us
variant = ""
```

`rfb_listen` takes any list of addresses. `[::]:5900` is every address of this computer, IPv4
and IPv6; on a computer with IPv6 turned off, use `0.0.0.0:5900`.

### Keyboard layout

The Mac sends which key you pressed, not which letter it makes. For accents and symbols to
come out right, Linux has to use the same layout as the Mac:

- **GNOME and KDE:** choose the Mac's layout in the desktop's keyboard settings.
- **Hyprland, Sway and niri:** set `layout` above to its XKB name, such as `es`, `de` or
  `latam`.

On the Linux desktop, ⌘ works as Super and ⌥ as Alt.

### Other files

`~/.config/ennyn-vnc` also holds:

| File | What it holds |
|---|---|
| `passwd` | The name and the password's hash. Read at each login. |
| `authorized_keys` | SSH public keys that may connect, one per line. Lines with options such as `command=` are ignored. Read at each login. |
| `ssh_host_ed25519_key` | This computer's SSH identity. Keep it private. |
