# Ennyn-vnc: macOS Screen Sharing findings

Run on 2026-12-12 against `probe/probe.py`, a logging server that copies wayshare's handshake
(wayshare commit `257791a4`, 2026-11-11).

**Scope.** Input, clipboard, resize and most login variants were run "local-direct": the probe
on this Mac at `127.0.0.1:5901`, Screen Sharing connected to `vnc://localhost:5901`. The SSH
half was then run against a CachyOS host on the LAN (openssh-server as stand-in for
Ennyn-vnc's own listener): probe bound to `127.0.0.1:5900` there, tunnel from the Mac, and one
complete DH login through it (`logs/tunnel-dh-only.jsonl`).

## 1. Environment

Full output in `env.txt`.

| | |
|---|---|
| macOS | 26.7.2 (25G332), arm64 |
| Screen Sharing | 6.1 (764.2.105.1); reports itself in ViewerInfo as app_id 2, app 6.1.0, OS 26.7.2 |
| SSH | OpenSSH_10.5p1, LibreSSL 3.3.6; `ssh -Q kex` lists `mlkem768x25519-sha256` |
| Keyboard layouts | Latin American (ID 89) only |

## 2. SSH tunnel

Linux host: CachyOS, kernel 7.3.8, OpenSSH_10.6p2. Raw lines in `logs/ssh-tunnel-kex.txt` and
`logs/ssh-kex-default.txt`.

| Question | Answer |
|---|---|
| kex with `ssh -v -N -L 5901:localhost:5900 user@linux-host` | **`ecdh-sha2-nistp256`. Not post-quantum.** |
| kex with `-o KexAlgorithms=^mlkem768x25519-sha256` added | `mlkem768x25519-sha256` |
| Which localhost form works | `vnc://localhost:5901`. No fallback (127.0.0.1, port 15900, loopback alias) was needed or tried. |
| Login through the tunnel | **Pass** (type 30, `ennyn-test`), ML-KEM tunnel, launched by `connect.command` |
| `connect.command` | **Works**, launched the double-click way (`open` on the file, which runs it in Terminal): tunnel up, port answered, Screen Sharing opened and reached the Linux probe, and on quitting Screen Sharing the tunnel, listener and control socket were gone |

**The default tunnel is not post-quantum.** The server lists `mlkem768x25519-sha256` first, and
macOS's client supports it, but Apple's ssh 10.5p1 puts `ecdh-sha2-nistp256` at the head of its
default `KexAlgorithms` and the client's order wins. No ssh config file on the Mac sets this;
it is the build default (`ssh -G` shows it). Client proposal:
`ecdh-sha2-nistp256,mlkem768x25519-sha256,sntrup761x25519-sha512,...`. Ennyn-vnc therefore has
to force the choice: either the launcher passes `KexAlgorithms`, or the 5922 listener offers
only post-quantum exchanges so nothing else can be negotiated.

Notes for the launcher:

- `open -g vnc://...` (background open) leaves the credential prompt invisible until Screen
  Sharing is activated. The script uses a plain `open`.
- If a Screen Sharing window for the same address is still open (for example stuck on
  "Reconnecting..."), `open vnc://localhost:5901` reuses that window instead of starting a new
  login. A fixed local port therefore inherits stale windows.
- The script's two `nc -z` port checks show up at the server as two connections that open and
  close with no bytes sent, before Screen Sharing's own pair. A server should not log these
  as errors either.
- Terminal leaves a "[Process completed]" window behind after the script exits.
- `ENNYN_SSH_KEY` selects a non-default key file. The run used a passphrase-less test key.

A raw-protocol check also ran through the ML-KEM tunnel with `probe/selftest_client.py`
(types 1, 2 and 30 complete, full 1920x1080 Raw frame received): `logs/tunnel-selftest.jsonl`.

## 3. Logins

| Variant | Offered | Prompt shown | Type picked | Result |
|---|---|---|---|---|
| pref-all | [36, 30, 2, 1] | name + password | **36 (SRP)** | Stops there by design (probe does not implement SRP) |
| dh-only | [30] | name + password | **30** | **Pass**, both local-direct and through the SSH tunnel. Logged in as `ennyn-test`, test pattern displayed |
| vncauth-only | [2] | password only | none sent (see section 4) | **Hangs on "Connecting..."** with a spec-conformant server. **Passes** once the server sends the challenge without waiting for a selection byte |
| none-only | [1] | none | none | **Fail**: "Authentication failed to "localhost" because the viewer and server are incompatible." |
| none-only, server says `003.888` | [1] | none | none | Same failure. Client still answers `RFB 003.889` |
| none-only, server says `003.008` | [1] | password only | n/a (RFB 3.3, server dictates) | Client answers `RFB 003.003`, is told type 1, and **still asks for a password**. Not taken further |

**"None" does not work inside the tunnel.** Screen Sharing 6.1 refuses a server that offers only
type 1, so users will always see a Screen Sharing credential prompt after the SSH login. The
least-friction working option is type 2 (one password field) or type 30 (name + password).

Two follow-up variants:

| Variant | Offered | Type picked | Result |
|---|---|---|---|
| pref-all, server says `003.888` | [36, 30, 2, 1] | **36** | Same as 889; client still answers `RFB 003.889` |
| vncauth + none | [2, 1] | none sent; proceeds as type 2 | Password-only prompt; login passes when the server sends the challenge unprompted. Type 1 is never chosen |

In the `003.888` run no prompt appeared: Screen Sharing reused the name `ennyn-test` from the
previous session to `localhost`, selected 36 about two seconds after connecting, and retried
once by itself after the failure. Whether that came from "Remember password" being ticked
earlier or from an in-app cache was not determined.

Screenshots: `none-only-incompatible.jpg`, `none-only-rfb888-incompatible.jpg`,
`none-only-rfb008-still-asks-password.jpg`, `vncauth-only-password-prompt.jpg`,
`pref-all-prompt-before-type-selection.jpg`, `dh-only-session-test-pattern.jpg`.

## 4. Differences from wayshare's code

1. **Two connections per login.** Connection 1 exchanges versions, reads the security type
   list, then sits idle while the credential prompt is on screen and is closed with no
   selection byte. Connection 2 repeats the exchange and logs in. `handshake.rs` will report
   connection 1 as a handshake timeout or read error; it should be treated as normal.
2. **Type 2 only: no selection byte.** When the list is exactly `[2]`, the client never sends
   the one-byte selection. It waits for the 16-byte challenge and answers it correctly (DES,
   bit-reversed key, as usual). `handshake.rs` does not offer type 2 at all; a server that adds
   it must send the challenge unprompted. Seen in `logs/local-direct-vncauth-only.jsonl`
   (hang) and `logs/local-direct-vncauth-only-assume.jsonl` (`no_selection_byte`, then
   `vnc_auth ok`). The same happens with `[2, 1]`
   (`logs/local-direct-vncauth-plus-none.jsonl`). With 30 or 36 in the list the client does
   send a selection byte, so the silence is specific to ending up on type 2.
3. **Input message type depends on the login type.** After type 30 every key and pointer event
   arrives as message 16 (encrypted block), as `session.rs` expects. After type 2 the client
   uses standard messages 4 and 5 instead, with keysyms only and no Mac key code. See section 5.
4. **ClientInit flags are `0xc1`**, not `0x81`: bit `0x40` is set in addition to wayshare's
   `CLIENT_FLAG_APPLE` (0x80) and shared (0x01). wayshare ignores it; meaning unknown.
5. **SetEncodings lists four encodings wayshare does not name:** 1011, 1002, 1107, 1109.
   Full list, sent twice:
   `[1011, 1002, 6, 16, -239, 1104, 1100, -223, 1101, 1105, 1107, 1109, 1110]`
   raw `0200000d000003f3000003ea0000000600000010ffffff11000004500000044cffffff210000044d00000451000004530000045500000456`.
   Raw (0) is not listed, but the client displayed the probe's Raw rectangles correctly.
6. **Message 10** arrives once right after ViewerInfo: `0a000001`. wayshare skips it as a
   4-byte message, which matches.
7. **SRP step 1** from 6.1 for user `admin` (length 16): `0000000c0000000561646d696e000000`.
8. **Downgrade to RFB 3.3.** To a server announcing `RFB 003.008` the client replies
   `RFB 003.003` (`524642203030332e3030330a`). wayshare rejects anything but 888/889.
9. **Key block layout.** In the 16-byte block, bytes 6-9 vary per event and bytes 12-13 were
   always `005c` on key events; wayshare reads neither. Example (`a` down):
   `ff01000000610558ee8e0000005c0000`.

Post-login opening sequence (identical for types 30 and 2): ViewerInfo (33), message 10,
SetEncodings, SetPixelFormat (32 bpp, depth 32, shifts 16/8/0), SetEncodings again,
AutoPasteboard on (21), FramebufferUpdateRequest, AutoFramebufferUpdate (9).
ViewerInfo raw:
`2100003e0001000000020000000600000001000000000000001a0000000700000002b0000c0390000000000040000000000000000000000000000000000000000000`
(feature bits 0, 2, 3, 20, 21, 30, 31, 32, 35, 81).

The probe advertised client messages `[0, 2, 3, 4, 5, 6, 9, 11, 21, 31, 33]` (wayshare's base
set plus its clipboard set). No unknown message type was received.

## 5. Input

### Key code format

| Login | Message | Carries |
|---|---|---|
| Type 30 (DH) | 16, AES-128-ECB with the DH session key, flags = 1 | X keysym (bytes 2-5) **and** Mac `kVK_*` code (bytes 14-15) |
| Type 2 (VNC password) | 4 (standard KeyEvent) | X keysym only |

wayshare's `kvk.rs` path therefore only applies to DH (and presumably SRP) sessions.

In DH sessions the key-up keysym can differ from the key-down keysym when Shift is released
first: `?` went down as `0x3f` and came up as `0x27`; `A` went down as `0x41` and up as `0x61`.
The key code is the same on both, so pair presses by key code.

### Modifiers

| Key | Keysym | kVK (DH session) | Notes |
|---|---|---|---|
| Left ⌘ | `0xffe9` (Alt_L) | `0x37` | |
| Right ⌘ | `0xffea` (Alt_R) | `0x36` | |
| Left ⌥ | `0xffe7` (Meta_L) | `0x3a` | |
| Right ⌥ | `0xffe8` (Meta_R) | `0x3d` | |
| Left ⌃ | `0xffe3` | `0x3b` | |
| Right ⌃ | not tested | | keyboard has none |
| Left ⇧ | `0xffe1` | `0x38` | |
| Right ⇧ | `0xffe2` | `0x3c` | |
| Caps Lock | `0xffe5` | `0x39` | Both sessions: key-down when switched on, key-up when switched off; letters typed in between arrive already uppercase (`0x41`) |
| fn | `0x0` | `0x3f` | DH session only: keysym 0 with the key code, down and up. The VNC-password session sends nothing |

⌘ and ⌥ are sent as Alt and Meta respectively, the reverse of what the names suggest.

### Special characters, Latin American layout

| Character | DH session (keysym / kVK) | VNC-password session (keysym) |
|---|---|---|
| ñ | `0xf1` / `0x29` | not typed |
| á (dead ´ then a) | dead key: keysym `0x0` / `0x21`; then `0xe1` / `0x00` | not typed |
| ü (dead key then u) | dead key: keysym `0x0` / `0x21`; then `0xfc` / `0x20` | not typed |
| ¿ | `0xbf` / `0x18` (and `?`: Shift + `0x3f` / `0x1b`) | `0xbf` |
| ¡ | Shift + `0xa1` / `0x18` (and `!`: Shift + `0x21` / `0x12`) | `0xa1` |
| @ | right ⌥ (`0xffe8`) + `0x40` / `0x0c` | not typed |

Dead keys: the dead key itself arrives with keysym 0 and its key code; the following key
arrives with the composed keysym and the base letter's key code. A server must use one scheme
consistently: either replay key codes (dead key then letter, composed by the Linux layout) or
use keysyms and drop the keysym-0 event. Mixing them would type the accent twice.

### Scroll and right-click

| Action | DH session | VNC-password session |
|---|---|---|
| Pointer move | message 16, mouse half of the block | message 5 |
| Left click | message 16, button mask 1 | message 5, button mask 1 |
| Right-click (two-finger) | message 16, button mask **2** | message 5, button mask **2** |
| Control-click | Control down (`0xffe3`) + mask 2 | not tested |
| Scroll | message 16, wheel bits in the mask: 8, 16 vertical; 32, 64 horizontal; one pulse per step | not tested |

Right-click uses mask 2, which standard RFB assigns to the middle button. No Apple scroll
message (23 / subtype 11) was sent; message 23 is not in wayshare's advertised set either.
Which wheel bit is up versus down was not separated in the log.

## 6. Clipboard and resize messages

**Clipboard.** On login the client sends AutoPasteboard on (21, `1500000100000000`). On copy,
when the Screen Sharing window regains focus:

1. Message 31 with flags = 1: the list of promised formats, no data.
2. The probe replies with server message 20, state 3 (`1400000400010003`), as wayshare does.
3. Message 31 with flags = 0: the data.

| Copied | Promised formats | Data size |
|---|---|---|
| Text (from a browser) | `public.html`, `public.utf8-plain-text`, `public.utf16-plain-text`, `com.apple.traditional-mac-plain-text`, `org.chromium.source-url`, `org.chromium.internal.source-rfh-token` | 913 bytes |
| Image (screen capture) | `public.png` | 115,662 bytes |

The payload is zlib, sync-flushed and never terminated (plain `zlib.decompress` fails; a
streaming inflate works), and the contents parse with wayshare's `pack.rs` format. Message 6
(ClientCutText) and message 11 were never sent. The same flow worked in both the DH and the
VNC-password session.

The data payloads are redacted in `logs/` because they held the tester's copied content.

**Resize, Zoom to Fit, full screen.** No message of any kind. The only related traffic is
AutoFramebufferUpdate (9) switching off (`value = 0xffffffff`) when the window loses focus and
on (`value = 0`) when it regains it. Message 29 (SetDisplayConfiguration) was not advertised by
the probe, so this says nothing about dynamic resolution.

## 7. Finder discovery

`dns-sd -R "ennyn-probe" _rfb._tcp local 5900`, run on this Mac:

- The service appears in Finder > Network as "ennyn-probe", Kind "Mac".
- Opening it shows "Not Connected" and a **Share Screen...** button.
- It is listed under Network, not as its own entry in the sidebar.

From the Linux host (`avahi-publish-service ennyn-probe-linux _rfb._tcp 5900`, with
`ufw allow 5353/udp`): same result. It appears under Network as "ennyn-probe-linux", Kind
"Mac", with a Share Screen... button, and resolves to `<hostname>.local:5900`.

Clicking Share Screen... for the Linux entry opened no Screen Sharing window and produced no
connection at the probe within about 15 seconds. The advertised port was not reachable
directly (probe bound to loopback, firewall closed), so this shows only that the button does
not go through any tunnel: it targets the advertised host and port. An `_rfb._tcp` record is
therefore only useful if that port is directly reachable.

Screenshots: `finder-network-ennyn-probe.jpg`, `finder-share-screen-button.jpg`,
`finder-network-ennyn-probe-linux.jpg`, `finder-share-screen-button-linux.jpg`,
`tunnel-dh-only-prompt-via-connect-command.jpg`.

## 8. Anything surprising

- macOS's ssh does not pick ML-KEM by default (section 2).
- "None" is rejected outright; the tunnel cannot remove the second login.
- The no-selection-byte behaviour for type 2 means a textbook RFB 3.8 handshake hangs.
- Choosing type 2 over type 30 changes the whole input path (plain messages 4/5, no key codes,
  no encryption). Inside an SSH tunnel that is acceptable, but layout handling then has to be
  keysym-based.
- The credential prompt appears before the client has chosen a type; its fields follow the
  offered list (name + password for 36/30, password only for 2).
- During the first pref-all run the tester signed in with the user name `admin` rather than
  `ennyn-test`; that is the name in the SRP step-1 capture.

## Files

- `env.txt`: environment.
- `probe/probe.py`: the probe. `--types`, `--version`, `--selection-timeout` select variants.
- `probe/connect.command`: tunnel launcher, tested against the CachyOS host.
- `probe/selftest_client.py`: minimal client used to check the probe and the tunnel.
- `logs/tunnel-*.jsonl`, `logs/ssh-*.txt`: Linux-side probe logs and kex evidence.
- `logs/local-direct-*.jsonl`: one file per variant. `dh-only` holds the first input pass,
  `vncauth-only-assume` the second, `dh-only-pass2` the DH re-check of click, ¿ ¡, Caps Lock and fn.
- `screenshots/`.
- `ref/wayshare` is not included in the zip; clone it at the commit above.
