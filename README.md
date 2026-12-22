# Ennyn-vnc

**See and control your Linux desktop from a Mac, with the Screen Sharing app the Mac already
has.** Nothing to install on the Mac.

- Shows up in Finder, like another Mac on your network
- Screen, keyboard, mouse and a shared clipboard for text
- Works with GNOME, KDE Plasma, Hyprland and Sway on Wayland
- Set up in one window, with no config files to edit
- Can ask you before each connection, or let people only watch

## Get started

<img src="docs/images/settings.png" align="right" width="290" alt="The Ennyn-vnc settings window: how to connect from a Mac, sharing, viewers, network, firewall and login">

### 1. Install it on the Linux computer

On **Ubuntu 24.04 or newer**, download the `.deb` file from the
[latest release](https://github.com/hivezga/ennyn-vnc/releases/latest): `amd64` for most PCs,
`arm64` for ARM. Then, in a terminal:

```sh
cd ~/Downloads
sudo apt install ./ennyn-vnc_*.deb
```

On another distribution, see [Install](docs/INSTALL.md).

### 2. Set it up

Open **Ennyn-vnc** from the app menu, then:

1. At the bottom, type a **new password** twice and press **Set password**. This is the
   password the Mac will ask for. Make it a long one.
2. Turn on **Allow direct connections**.
3. If there is an **Open** button under Firewall, press it.
4. Press **Save**.

Ennyn-vnc is now running, and starts by itself each time you log in. The top of the window
shows the address for the Mac.

### 3. Connect from the Mac

Open **Finder**, choose **Network** in the sidebar, open your Linux computer and click
**Share Screen...** Enter the name and password from step 2.

Not in the list? Open the **Screen Sharing** app and type the address from the top of the
settings window, such as `desk.local`.

<br clear="right">

> [!IMPORTANT]
> Direct connections are for your home or office network, or a VPN. By default only the
> password is encrypted, not the picture or what you type. Never forward the port from your
> router to the internet. To connect over a network you don't trust,
> [connect through SSH](docs/CONNECT.md#through-ssh).

## Learn more

| I want to... | Read |
|---|---|
| install on another distribution, update or uninstall | [Install](docs/INSTALL.md) |
| connect over SSH or a VPN, or reach a computer nobody is sitting at | [Connect](docs/CONNECT.md) |
| change what is shared, approve viewers, or use the command line | [Settings and commands](docs/SETTINGS.md) |
| fix something that doesn't work | [Troubleshooting](docs/TROUBLESHOOTING.md) |

## What it works with

| | |
|---|---|
| **Linux desktop** | GNOME, KDE Plasma 6, Hyprland 0.56 or newer, or Sway, in a Wayland session. niri has support that nobody has tried on a real session yet. |
| **Mac** | Tested with macOS 26. Other versions have not been tried. |

Ennyn-vnc is young. Sessions from a real Mac have worked on Hyprland, GNOME 50 and KDE
Plasma 6.6; Sway has been tested only with a scripted client.
[Testing](docs/TESTING.md) lists exactly what has been checked.

### What it can't do yet

- **Sound and file transfer.** Screen Sharing plays sound only between two Macs.
- **Resize the desktop** to fit the Mac's window. You see one monitor at a time at its own
  resolution, or a [virtual display](docs/SETTINGS.md#sharing) of a size you choose.
- **Show the login screen.** It runs inside your session, so you have to be logged in. See
  [After a reboot](docs/CONNECT.md#after-a-reboot).
- **Share a locked GNOME screen.** GNOME stops all screen sharing while it is locked.
- **Change the pointer's shape on Hyprland.** It is always an arrow there.

## Help and feedback

Try [Troubleshooting](docs/TROUBLESHOOTING.md) first. If that doesn't help,
[open an issue](https://github.com/hivezga/ennyn-vnc/issues) with your distribution, your
desktop and what `ennyn-vnc check` prints. It lists your user name and SSH key fingerprints,
so remove what you don't want to share.

## For developers

[Architecture](docs/ARCHITECTURE.md) explains how it works, [Plan](docs/PLAN.md) what is done
and what is next, and [Install](docs/INSTALL.md#build-it-yourself) how to build it.

Licensed under [Apache-2.0](LICENSE). The protocol, input, clipboard and capture code comes
from [wayshare](https://github.com/wesleygrimes/wayshare), also Apache-2.0; see
[NOTICE](NOTICE).
