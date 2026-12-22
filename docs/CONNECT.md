# Connect from the Mac

There are two ways in. Both ask for the name and password you set in Ennyn-vnc.

| | [Directly](#directly) | [Through SSH](#through-ssh) |
|---|---|---|
| **Use it on** | your home or office network, or a VPN | any network |
| **On the Mac** | click the computer in Finder | double-click a small script you copy over once |
| **Encrypted** | the password; everything if you turn on **Encrypt the whole session** | everything |
| **To set up** | turn on **Allow direct connections** | add the Mac's SSH key |

## Directly

Turn on **Allow direct connections** in the settings window, press **Open** under Firewall if
the button is there, and **Save**. Then, on the Mac, use either of these:

- **Finder:** choose **Network** in the sidebar, open your Linux computer and click
  **Share Screen...**
- **Screen Sharing app:** type the address shown at the top of the settings window, such as
  `desk.local`, or the computer's IP address.

Finder lists only computers on the same local network. Over a VPN, type the address.

### Staying safe

- **Use it only on a network you trust, or over a VPN** such as Tailscale or WireGuard. Never
  forward the port from your router to the internet.
- **Use a long password.** Wrong guesses are slowed to about one a second, but the password is
  all that stands between that network and your desktop.
- **Consider turning on Encrypt the whole session.** Without it, others on the network could
  see the picture, the clipboard and what you type, including other passwords. It has been
  checked with a Mac on Hyprland, but not yet on GNOME or KDE. It does not prove to the Mac
  that it reached the right computer, so on a network you don't trust, use a VPN or SSH.

### Only over a VPN

The switch listens on every network the computer is on. To accept connections only through
your VPN, name its address in `~/.config/ennyn-vnc/config.toml` instead:

```toml
rfb_listen = ["100.101.102.103:5900"]
```

Then restart Ennyn-vnc from the tray menu. If the VPN comes up after you log in, Ennyn-vnc keeps trying every 5 seconds until the address is
there.

## Through SSH

Ennyn-vnc has its own small SSH server on port 5922, so you don't need to install one. It
allows this connection and nothing else: no shell, no commands, no file access.

### Set it up once

1. **On the Mac,** open Terminal and copy your public key:

   ```sh
   pbcopy < ~/.ssh/id_ed25519.pub
   ```

   If it says there is no such file, create a key with `ssh-keygen -t ed25519`, then try
   again.

2. **On the Linux computer,** paste that line into the file
   `~/.config/ennyn-vnc/authorized_keys`, one key per line. If you have the key as a file,
   `ennyn-vnc setup --key id_ed25519.pub` does the same.

3. If a firewall is on, press **Open** under Firewall in the settings window. If you will
   connect from outside your network, allow port 5922 in the firewall and forward it in your
   router yourself.

4. **On the Linux computer,** create the script for the Mac, with the address the Mac uses to
   reach this computer:

   ```sh
   ennyn-vnc launcher --host desk.local
   ```

5. Copy the new file, `ennyn-connect.command`, to the Mac.

### Connect

Double-click `ennyn-connect.command` on the Mac. It opens an encrypted tunnel, starts Screen
Sharing, and closes the tunnel when you quit Screen Sharing.

- **macOS won't run it?** Run `chmod +x ennyn-connect.command` once in Terminal, in the folder
  that holds the file.
- **Your key has another name?** Add `--ssh-key ~/.ssh/that_key` to the `launcher` command.
- **You deleted `ssh_host_ed25519_key` on the Linux computer?** Create the script again: it
  accepts only the server it was made for.

### Without the script

```sh
ssh -N -p 5922 -L 5901:localhost:5900 ennyn@desk.local
```

Leave that running, and in a second Terminal window:

```sh
open vnc://localhost:5901
```

The name before the `@` doesn't matter; the key does.

## A computer nobody is sitting at

### Locked and blank screens

- **GNOME** stops all screen sharing while the screen is locked or blank, and stays out of
  reach until someone unlocks it at the computer. To prevent that, set **Screen Blank** to
  **Never** (Settings, Power) and turn off **Automatic Screen Lock** (Settings, Privacy &
  Security, Screen Lock). `ennyn-vnc setup` offers to do both. Anyone at the computer can
  then use it.
- **KDE Plasma** stays connected but shows a locked screen as black. Type your Linux password
  and press Return to unlock it.

### After a reboot

Ennyn-vnc runs inside your desktop session, so it can't show the login screen. To reach the
computer after a reboot:

1. Have Linux log you in at startup. `ennyn-vnc setup` ends by printing how to do that for
   your login screen (SDDM, GDM, greetd or LightDM). It changes system files, so you run it
   yourself.
2. Add `lock_on_start = true` to `~/.config/ennyn-vnc/config.toml`. Your session then locks as
   soon as it starts, and you unlock it from the Mac.

On Hyprland and Sway, locking needs a helper that answers the system's lock request: hypridle
with `lock_cmd = hyprlock`, or swayidle with `lock 'swaylock'`.

This doesn't work on GNOME, which can't be shared while it is locked.

## How it is protected

- By default, Ennyn-vnc's screen sharing port listens only on the computer itself. **Allow
  direct connections** opens it to the network, and only then does the computer show up in
  Finder.
- The SSH server accepts public keys only. With no keys in `authorized_keys`, it lets nobody
  in. To turn it off, add `--no-ssh` after `serve` in
  `~/.config/systemd/user/ennyn-vnc.service`, then run
  `systemctl --user daemon-reload && systemctl --user restart ennyn-vnc`. Running
  `ennyn-vnc setup` again undoes that.
- SSH connections use a post-quantum key exchange (`mlkem768x25519-sha256`). The keys that
  identify the two computers are Ed25519, which is not post-quantum.
- Screen Sharing's own login protects the password with an older method that doesn't verify
  the server. Rely on the VPN or SSH, not on that login, to keep strangers out.
- The password is stored as an Argon2id hash. Wrong passwords are answered one at a time, a
  second apart, across all connections.
- Other people with an account on the Linux computer can also try the password.
- Whoever logs in controls your desktop as you, unless you turn on **View only**.
