# Install

Everything here happens on the Linux computer. The Mac needs nothing.

- [Ubuntu and Debian](#ubuntu-and-debian)
- [Arch](#arch)
- [Other distributions](#other-distributions)
- [Set it up](#set-it-up)
- [Update](#update)
- [Uninstall](#uninstall)
- [Build it yourself](#build-it-yourself)

## Ubuntu and Debian

The package needs Ubuntu 24.04 or Debian 13, or newer. It has been tested on Ubuntu 26.04.

1. Download the `.deb` file from the
   [latest release](https://github.com/hivezga/ennyn-vnc/releases/latest): `amd64` for most
   PCs, `arm64` for ARM computers.
2. Install it:

   ```sh
   cd ~/Downloads
   sudo apt install ./ennyn-vnc_*.deb
   ```

If `apt` ends with a note that the download was "performed unsandboxed as root", ignore it:
the package is installed.

## Arch

The package is built from this repository:

```sh
git clone https://github.com/hivezga/ennyn-vnc
cd ennyn-vnc/contrib/arch
makepkg -si
```

Install `avahi` as well if you want the computer to show up in Finder.

## Other distributions

The release archive installs into your home folder, without root. It needs glibc 2.39,
PipeWire, GTK 4 and libadwaita 1.5, or newer. Recent releases of the big distributions have
them.

1. Download the `.tar.gz` file from the
   [latest release](https://github.com/hivezga/ennyn-vnc/releases/latest): `x86_64` for most
   PCs, `aarch64` for ARM computers.
2. Unpack it and run the installer:

   ```sh
   cd ~/Downloads
   tar -xzf ennyn-vnc-*-linux.tar.gz
   cd ennyn-vnc-*-linux
   sh install.sh
   ```

This puts `ennyn-vnc` and `ennyn-vnc-tray` in `~/.local/bin` and adds Ennyn-vnc to the app
menu. If the installer says that `~/.local/bin` is not on your PATH, the app menu entry still
works; in a terminal, type `~/.local/bin/ennyn-vnc` instead of `ennyn-vnc`.

## Set it up

**In a window:** open **Ennyn-vnc** from the app menu and follow
[the steps in the README](../README.md#2-set-it-up).

**In a terminal:** run this as yourself, not with `sudo`:

```sh
ennyn-vnc setup
```

It asks for a password, whether to allow direct connections, and whether to open the
firewall. It then starts Ennyn-vnc and has it start with your desktop session. You can run it
again at any time; it keeps the password you set.

| Option | What it does |
|---|---|
| `--direct` | Allow direct connections without asking. |
| `--no-direct` | Allow only connections through SSH. |
| `--key FILE` | Let in the Mac with this SSH public key. |
| `--no-service` | Don't start Ennyn-vnc with the session. |
| `--no-tray` | Don't install the tray icon. |
| `--yes` | Take the default answers. Set the password with `ennyn-vnc passwd`. |

## Update

Install the new version the way you installed the first one. Your settings and password stay.
Then log out and in again, or run `ennyn-vnc setup`, which restarts Ennyn-vnc on the new
version unless someone is connected.

## Uninstall

1. In the settings window, press **Close** under Firewall, if you opened it before.
2. Choose **Quit the tray icon** in the tray menu.
3. Stop Ennyn-vnc and remove what it added to your account:

   ```sh
   systemctl --user disable --now ennyn-vnc
   rm -f ~/.config/systemd/user/ennyn-vnc.service
   rm -f ~/.config/autostart/ennyn-vnc-tray.desktop
   rm -f ~/.local/share/applications/io.github.hivezga.EnnynVnc.desktop
   rm -f ~/.local/share/applications/ennyn-vnc.desktop
   rm -f ~/.local/share/icons/hicolor/scalable/apps/io.github.hivezga.EnnynVnc.svg
   ```

4. Remove the program itself:

   - Ubuntu and Debian: `sudo apt remove ennyn-vnc`
   - Arch: `sudo pacman -R ennyn-vnc`
   - From the archive: `rm ~/.local/bin/ennyn-vnc ~/.local/bin/ennyn-vnc-tray`

Your settings, password and SSH keys stay in `~/.config/ennyn-vnc`. Delete that folder too if
you don't plan to come back.

## Build it yourself

You need Rust 1.89 or newer, clang, CMake, pkg-config, and the development packages for
libgbm, PipeWire, GTK 4 and libadwaita. On Ubuntu:

```sh
sudo apt install build-essential clang cmake pkg-config libclang-dev \
  libgbm-dev libpipewire-0.3-dev libgtk-4-dev libadwaita-1-dev
```

Then, in a checkout of this repository:

```sh
cargo install --locked --path . --root ~/.local
~/.local/bin/ennyn-vnc setup
```

Add `--no-default-features` to build only the server, without the tray icon and the settings
window.
