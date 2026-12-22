# Troubleshooting

Start with the **Connect from a Mac** row at the top of the settings window. It says what is
missing, or which address to use.

- [The Mac can't find or reach the computer](#the-mac-cant-find-or-reach-the-computer)
- [The Mac says the name or password is wrong](#the-mac-says-the-name-or-password-is-wrong)
- [Ennyn-vnc doesn't start](#ennyn-vnc-doesnt-start)
- [The screen goes black or the connection ends](#the-screen-goes-black-or-the-connection-ends)
- [Keys type the wrong characters](#keys-type-the-wrong-characters)
- [The wrong monitor is shown](#the-wrong-monitor-is-shown)
- [There is no tray icon](#there-is-no-tray-icon)
- [A changed setting has no effect](#a-changed-setting-has-no-effect)
- [Look at the log](#look-at-the-log)

## The Mac can't find or reach the computer

**It isn't in Finder's Network list.** Open the Screen Sharing app and type the address from
the top of the settings window. If that works, only the listing is missing:

- **Allow direct connections** and **Show in Finder** must both be on and saved.
- Finder lists only computers on the same local network, not over most VPNs.
- The listing needs Avahi. Check it with `systemctl status avahi-daemon`, and install
  `avahi-daemon` (Ubuntu, Debian) or `avahi` (Arch, Fedora) if it is missing.

**The address doesn't work either:**

1. Run `ennyn-vnc status` on the Linux computer. If it can't reach Ennyn-vnc, press **Save**
   in the settings window to start it.
2. Look at **Firewall** in the settings window. If **Open** can be pressed, press it. It
   allows the networks the computer is on at that moment, so after moving to a new network,
   press **Close** and then **Open**.
3. Type the computer's IP address instead of its name. `hostname -I` shows it.
4. Guest Wi-Fi often keeps devices from reaching each other. Put both computers on the same
   normal network.

## The Mac says the name or password is wrong

- Use the name and password you set in Ennyn-vnc, not those of your Mac or Linux account.
  The name is shown at the bottom of the settings window.
- If **Ask before each viewer connects** is on, someone has to press **Allow** on the Linux
  computer within a minute. Until then the Mac waits; after that it shows a failed login.
- To set a new password, use the settings window or run `ennyn-vnc passwd`. It works from the
  next login.

## Ennyn-vnc doesn't start

Press **Save** in the settings window: if the server doesn't start, the message says why. The
usual reasons:

| Message | What to do |
|---|---|
| **no usable password yet** | Set a password at the bottom of the window, then press **Save**. |
| **binding the RFB server to ...** | Another program uses port 5900, often another VNC or remote desktop server: turn that one off. If you listed an address of your own in `rfb_listen`, check that the computer has it now. |

Ennyn-vnc needs a Wayland session of a [supported desktop](../README.md#what-it-works-with).
`echo $XDG_SESSION_TYPE` should print `wayland`; if it prints `x11`, choose the Wayland
session on the login screen.

## The screen goes black or the connection ends

- **GNOME** ends the connection when the screen locks or goes blank, and refuses new ones
  until someone unlocks it at the computer.
- **KDE Plasma** shows a black picture while locked. Type your Linux password and press
  Return.

[A computer nobody is sitting at](CONNECT.md#a-computer-nobody-is-sitting-at) explains how to
avoid both.

## Keys type the wrong characters

Linux and the Mac have to use the same keyboard layout. See
[Keyboard layout](SETTINGS.md#keyboard-layout).

## The wrong monitor is shown

Choose it under **Monitor** in the settings window, or under **Shared monitor** in the tray
menu. The picture switches while you are connected.

## There is no tray icon

Everything works without it: open **Ennyn-vnc** from the app menu for the settings.

- **GNOME** needs the AppIndicator extension. Ubuntu includes it; elsewhere, install
  "AppIndicator and KStatusNotifierItem Support" from
  [extensions.gnome.org](https://extensions.gnome.org).
- **Hyprland and Sway** need a bar with a tray, such as Waybar.

**The settings window opens every time you log in?** That happens when there is no tray to
put the icon in. Add one as above, or stop the icon from starting:

```sh
rm ~/.config/autostart/ennyn-vnc-tray.desktop
```

## A changed setting has no effect

Save doesn't restart Ennyn-vnc while someone is connected or waiting to be let in. Press
**Restart** in the message, or **Save** again after they leave.

If you started `ennyn-vnc serve` yourself in a terminal, restart it there.

## Look at the log

```sh
journalctl --user -u ennyn-vnc -e
```

For more detail, stop the service and run Ennyn-vnc in a terminal while you try again:

```sh
systemctl --user stop ennyn-vnc
ENNYN_LOG=debug ennyn-vnc serve
```

> [!WARNING]
> In version 0.4.4 and older, a debug log can contain keys typed and text copied on the Mac,
> including passwords. Don't type or copy any while it runs. Newer versions log only that a
> key was pressed or text was copied, not what it was.

Press Ctrl+C when you're done, then start it again with `systemctl --user start ennyn-vnc`.

**The picture is empty or broken on Hyprland or Sway?** Try the other way of reading the
screen: `ENNYN_CAPTURE=wlr ennyn-vnc serve`, or `ENNYN_CAPTURE=ext`.

Still stuck? [Open an issue](https://github.com/hivezga/ennyn-vnc/issues). A
normal log is usually enough. Look through it before you attach it: it can contain names and
network addresses.
