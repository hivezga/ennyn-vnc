#!/usr/bin/env python3
"""Ennyn-vnc logging probe: a fake Apple-dialect RFB server for macOS Screen Sharing.

Copies the handshake of wayshare (github.com/wesleygrimes/wayshare, Apache-2.0):
sends `RFB 003.889\\n`, offers a configurable list of security types, and sends
wayshare's extended ServerInit for a 1920x1080 test pattern. After login every client
message is decoded and written as one JSON line; unknown messages are logged as raw hex.

Security types:
   1  None                 completes login
   2  VNC password         completes login (password `ennyntst`)
  30  Apple Diffie-Hellman completes login (user `ennyn-test`, password `ennyn-test-pw`)
  36  Apple SRP            only records that the client picked it, then fails the login

Plain Python 3.8+. Types 2 and 30 need `pip install cryptography`; type 1 needs nothing.

  python3 probe.py --types 36,30,2,1 --log logs/pref-all.jsonl
"""
import argparse
import asyncio
import hashlib
import json
import os
import struct
import sys
import time
import zlib

VNC_PASSWORD = b"ennyntst"
DH_USER = "ennyn-test"
DH_PASSWORD = b"ennyn-test-pw"

WIDTH, HEIGHT = 1920, 1080
BAND_H, BAND_STEP = 40, 20
FRAME_INTERVAL = 0.1

# wayshare BASE_CLIENT_MESSAGES plus its clipboard CLIENT_MSGS. 18/28/29 (stream
# encryption, HP media, display config) are left out: they need real server replies.
DEFAULT_CMDS = [0, 2, 3, 4, 5, 6, 9, 11, 21, 31, 33]

# RFC 3526 group 14, as in wayshare src/rfb/dh.rs
MODP_2048 = int(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD"
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED"
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F"
    "83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B"
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA0510"
    "15728E5A8AACAA68FFFFFFFFFFFFFFFF",
    16,
)
DH_LEN = 256

MSG_NAMES = {
    0: "SetPixelFormat", 2: "SetEncodings", 3: "FramebufferUpdateRequest", 4: "KeyEvent",
    5: "PointerEvent", 6: "ClientCutText", 9: "AutoFramebufferUpdate", 11: "ClipboardRequest",
    16: "EncryptedEvent", 18: "SetEncryption", 21: "AutoPasteboard", 23: "EventMessage2",
    26: "SetKeyboardInputSource", 28: "MediaStreamConfig", 29: "SetDisplayConfiguration",
    31: "ClipboardSend", 33: "ViewerInfo",
}
EVENT2_NAMES = {
    1: "GestureBegin", 2: "GestureEnd", 3: "Magnify", 4: "SmartZoom", 5: "Rotate", 6: "Swipe",
    7: "Lookup", 8: "GestureScroll", 9: "LegacyScroll", 11: "Scroll", 12: "KeyMouse",
}
ENC_NAMES = {
    0: "Raw", 1: "CopyRect", 2: "RRE", 5: "Hextile", 6: "Zlib", 16: "ZRLE", -223: "DesktopSize",
    -239: "RichCursor", 1100: "CursorPosition", 1101: "DisplayInfo", 1103: "Encryption",
    1104: "CursorAlpha", 1105: "DisplayInfo2", 1110: "DeviceInfo",
}


# ---------------------------------------------------------------- crypto helpers

def _ciphers():
    try:
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
    except ImportError:
        raise RuntimeError("security types 2 and 30 need: pip install cryptography")
    try:
        from cryptography.hazmat.decrepit.ciphers.algorithms import TripleDES
    except ImportError:
        TripleDES = algorithms.TripleDES
    return Cipher, algorithms, modes, TripleDES


def aes_ecb_decrypt(key, data):
    Cipher, algorithms, modes, _ = _ciphers()
    d = Cipher(algorithms.AES(key), modes.ECB()).decryptor()
    return d.update(data) + d.finalize()


def vnc_des_response(password, challenge):
    """Classic VNC auth: DES-ECB with each key byte bit-reversed."""
    Cipher, _, modes, TripleDES = _ciphers()
    key = bytes(int("{:08b}".format(b)[::-1], 2) for b in password.ljust(8, b"\0")[:8])
    e = Cipher(TripleDES(key * 3), modes.ECB()).encryptor()
    return e.update(challenge) + e.finalize()


# ---------------------------------------------------------------- logging

class Log:
    def __init__(self, path):
        self.f = open(path, "a", buffering=1) if path else None
        self.t0 = time.time()

    def write(self, conn, event, quiet=False, **fields):
        rec = {"t": round(time.time() - self.t0, 4), "conn": conn, "event": event}
        rec.update(fields)
        line = json.dumps(rec, ensure_ascii=False)
        if self.f:
            self.f.write(line + "\n")
        if not quiet:
            print(line if len(line) < 400 else line[:400] + "...", file=sys.stderr, flush=True)


def hx(b, limit=None):
    if limit is not None and len(b) > limit:
        return b[:limit].hex() + "...(+%d bytes)" % (len(b) - limit)
    return b.hex()


# ---------------------------------------------------------------- wire format

def server_cmds_bitmap(types):
    bits = bytearray(16)
    for t in types:
        bits[t // 8] |= 0x80 >> (t % 8)
    return bytes(bits)


NATIVE_PF = dict(bpp=32, depth=24, big_endian=0, true_colour=1, red_max=255, green_max=255,
                 blue_max=255, red_shift=16, green_shift=8, blue_shift=0)


def pf_to_bytes(pf):
    return struct.pack(">BBBBHHHBBB3x", pf["bpp"], pf["depth"], pf["big_endian"], pf["true_colour"],
                       pf["red_max"], pf["green_max"], pf["blue_max"],
                       pf["red_shift"], pf["green_shift"], pf["blue_shift"])


def pf_from_bytes(b):
    keys = ("bpp", "depth", "big_endian", "true_colour", "red_max", "green_max", "blue_max",
            "red_shift", "green_shift", "blue_shift")
    return dict(zip(keys, struct.unpack(">BBBBHHHBBB3x", b)))


def server_init(name, apple, cmds):
    """wayshare handshake.rs server_init(): the name field carries a 22-byte Apple header."""
    field = b""
    if apple:
        field += struct.pack(">HI", 0, 1 << 5)  # MAX_DISPLAYS << 5
        field += server_cmds_bitmap(cmds)
    field += name.encode()
    return struct.pack(">HH", WIDTH, HEIGHT) + pf_to_bytes(NATIVE_PF) + struct.pack(">I", len(field)) + field


def pack_pixel(pf, r, g, b):
    v = ((r * pf["red_max"] // 255) << pf["red_shift"]
         | (g * pf["green_max"] // 255) << pf["green_shift"]
         | (b * pf["blue_max"] // 255) << pf["blue_shift"])
    n = pf["bpp"] // 8
    return v.to_bytes(n, "big" if pf["big_endian"] else "little")


def decode_block(plain, flags):
    """16-byte key/mouse block, wayshare messages.rs EventBlock + input apply_block()."""
    out = {}
    if plain[0] not in (0, 0xFF) or plain[10] not in (0, 0xFF):
        return None
    has_key, has_mouse = plain[0] == 0xFF, plain[10] == 0xFF
    if has_key:
        out["key_down"] = plain[1] != 0
        out["keysym"] = "0x%x" % struct.unpack(">I", plain[2:6])[0]
        if not has_mouse:
            out["kvk"] = "0x%02x" % struct.unpack(">H", plain[14:16])[0]
            out["kvk_valid_flag"] = bool(flags & 1)
    if has_mouse:
        out["buttons"] = plain[11]
        out["x"], out["y"] = struct.unpack(">hh", plain[12:16])
    return out


# ---------------------------------------------------------------- session

class Session:
    def __init__(self, rd, wr, cfg, log, conn):
        self.rd, self.wr, self.cfg, self.log, self.conn = rd, wr, cfg, log, conn
        self.key = None            # AES-128 session key (type 30 only)
        self.pf = dict(NATIVE_PF)
        self.rows = None
        self.band_y = 0
        self.want_full = False
        self.pending = False
        self.auto = False
        self.wlock = asyncio.Lock()

    def ev(self, event, quiet=False, **f):
        self.log.write(self.conn, event, quiet=quiet, **f)

    async def send(self, data):
        async with self.wlock:
            self.wr.write(data)
            await self.wr.drain()

    async def fail(self, reason):
        await self.send(struct.pack(">II", 1, len(reason)) + reason.encode())

    # ---- handshake ----

    async def handshake(self):
        cfg = self.cfg
        await self.send(("RFB 003.%03d\n" % cfg.version).encode())
        client_version = await self.rd.readexactly(12)
        self.ev("client_version", value=client_version.decode("latin1"), raw=client_version.hex())
        try:
            minor = int(client_version[8:11])
        except ValueError:
            minor = 889
        legacy = minor < 7  # RFB 3.3: the server dictates one type as a u32, no list
        if legacy:
            sel = cfg.types[0]
            await self.send(struct.pack(">I", sel))
            self.ev("rfb33_server_dictated_security_type", selected=sel,
                    note="client answered with a pre-3.7 version; not part of wayshare's handshake")
        else:
            await self.send(bytes([len(cfg.types)] + cfg.types))
            self.ev("offered_security_types", types=cfg.types)
            try:
                wait = cfg.selection_timeout if cfg.selection_timeout > 0 else None
                sel = (await asyncio.wait_for(self.rd.readexactly(1), wait))[0]
                self.ev("client_selected_security_type", selected=sel)
            except asyncio.TimeoutError:
                # Experiment: the viewer sat silent after the list; carry on as if it chose
                # the first offered type and see what it does.
                sel = cfg.types[0]
                self.ev("no_selection_byte", waited_s=cfg.selection_timeout, assumed=sel)
        if sel not in cfg.types:
            await self.fail("unsupported security type")
            return False
        if sel == 1:
            if not legacy:  # 3.3 has no SecurityResult after None
                await self.send(struct.pack(">I", 0))
        elif sel == 2:
            challenge = os.urandom(16)
            await self.send(challenge)
            resp = await self.rd.readexactly(16)
            ok = resp == vnc_des_response(VNC_PASSWORD, challenge)
            self.ev("vnc_auth", ok=ok)
            if not ok:
                await self.fail("authentication failed")
                return False
            await self.send(struct.pack(">I", 0))
        elif sel in (30, 31, 32):
            if not await self.dh_auth():
                return False
            await self.send(struct.pack(">I", 0))
        elif sel == 36:
            try:
                n = struct.unpack(">I", await asyncio.wait_for(self.rd.readexactly(4), 5))[0]
                step1 = await asyncio.wait_for(self.rd.readexactly(min(n, 0x8000)), 5)
                self.ev("srp_step1", length=n, raw=step1.hex(),
                        ascii="".join(chr(c) if 32 <= c < 127 else "." for c in step1))
            except (asyncio.TimeoutError, asyncio.IncompleteReadError) as e:
                self.ev("srp_step1_not_received", error=repr(e))
            self.ev("srp_not_implemented", note="probe only records that the client picked 36")
            await self.send(bytes([0, 0, 0, 1, 0]))
            return False
        else:
            await self.fail("unsupported security type")
            return False

        flags = (await self.rd.readexactly(1))[0]
        apple = bool(flags & 0x80)
        self.ev("client_init", flags="0x%02x" % flags, shared=bool(flags & 1), apple=apple)
        si = server_init(cfg.name, apple, cfg.cmds)
        await self.send(si)
        self.ev("server_init_sent", apple_extended=apple, cmds=cfg.cmds, raw=si.hex())
        return True

    async def dh_auth(self):
        priv = int.from_bytes(os.urandom(DH_LEN), "big")
        pub = pow(2, priv, MODP_2048)
        await self.send(struct.pack(">HH", 2, DH_LEN) + MODP_2048.to_bytes(DH_LEN, "big")
                        + pub.to_bytes(DH_LEN, "big"))
        reply = await self.rd.readexactly(128 + DH_LEN)
        a = int.from_bytes(reply[128:], "big")
        if not 1 < a < MODP_2048 - 1:
            self.ev("dh_auth", ok=False, error="client public key out of range")
            await self.fail("authentication failed")
            return False
        key = hashlib.md5(pow(a, priv, MODP_2048).to_bytes(DH_LEN, "big")).digest()
        plain = aes_ecb_decrypt(key, reply[:128])
        user = plain[:64].split(b"\0")[0].decode("utf-8", "replace")
        password = plain[64:].split(b"\0")[0]
        ok = user == DH_USER and password == DH_PASSWORD
        self.ev("dh_auth", ok=ok, username=user, password_matches=password == DH_PASSWORD,
                password_len=len(password))
        if not ok:
            await self.fail("authentication failed")
            return False
        self.key = key
        return True

    # ---- frames ----

    def build_rows(self):
        pf = self.pf
        bg = b"".join(pack_pixel(pf, x * 255 // WIDTH, 96 if (x // 120) % 2 else 48,
                                 255 - x * 255 // WIDTH) for x in range(WIDTH))
        band = pack_pixel(pf, 255, 255, 255) * WIDTH
        self.rows = (bg, band)

    @staticmethod
    def rect(x, y, w, h, data):
        return struct.pack(">HHHHi", x, y, w, h, 0) + data

    async def send_frame(self, full):
        if self.rows is None:
            self.build_rows()
        bg, band = self.rows
        old = self.band_y
        new = (old + BAND_STEP) % (HEIGHT - BAND_H)
        self.band_y = new
        if full:
            body = bg * new + band * BAND_H + bg * (HEIGHT - new - BAND_H)
            msg = struct.pack(">BxH", 0, 1) + self.rect(0, 0, WIDTH, HEIGHT, body)
        else:
            msg = (struct.pack(">BxH", 0, 2) + self.rect(0, old, WIDTH, BAND_H, bg * BAND_H)
                   + self.rect(0, new, WIDTH, BAND_H, band * BAND_H))
        await self.send(msg)

    async def frame_loop(self):
        while True:
            await asyncio.sleep(FRAME_INTERVAL)
            if self.want_full:
                self.want_full = self.pending = False
                await self.send_frame(True)
            elif self.pending or self.auto:
                self.pending = False
                await self.send_frame(False)

    # ---- client messages ----

    async def read_message(self):
        rd = self.rd
        kind = (await rd.readexactly(1))[0]
        raw = bytes([kind])

        async def take(n):
            nonlocal raw
            b = await rd.readexactly(n)
            raw += b
            return b

        f = {}
        quiet = False
        if kind == 0:
            b = await take(19)
            self.pf = pf_from_bytes(b[3:])
            self.rows = None
            f = dict(self.pf)
        elif kind == 2:
            n = struct.unpack(">xH", await take(3))[0]
            encs = list(struct.unpack(">%di" % n, await take(4 * n)))
            f["encodings"] = encs
            f["names"] = [ENC_NAMES.get(e, "?") for e in encs]
        elif kind == 3:
            inc, x, y, w, h = struct.unpack(">BHHHH", await take(9))
            f = dict(incremental=bool(inc), x=x, y=y, w=w, h=h)
            quiet = True
            if inc:
                self.pending = True
            else:
                self.want_full = True
        elif kind == 4:
            down, keysym = struct.unpack(">BxxI", await take(7))
            f = dict(down=bool(down), keysym="0x%x" % keysym)
        elif kind == 5:
            buttons, x, y = struct.unpack(">BHH", await take(5))
            f = dict(buttons=buttons, x=x, y=y)
            quiet = True
        elif kind == 6:
            n = struct.unpack(">xxxI", await take(7))[0]
            text = await take(n)
            f = dict(length=n, text=text.decode("utf-8", "replace"))
        elif kind == 9:
            value, x, y, w, h = struct.unpack(">xxxIHHHH", await take(15))
            self.auto = value != 0xFFFFFFFF
            f = dict(value=value, enabled=self.auto, x=x, y=y, w=w, h=h)
        elif kind == 11:
            flags, opaque = struct.unpack(">BxxI", await take(7))
            f = dict(flags=flags, session=opaque)
        elif kind == 16:
            b = await take(17)
            f = self.event_block(b[0], b[1:])
        elif kind == 18:
            cmd, param, count = struct.unpack(">xHHH", await take(7))
            f = dict(cmd=cmd, param=param, methods=list(struct.unpack(">%dI" % count, await take(4 * count))))
        elif kind == 21:
            cmd = struct.unpack(">xH4x", await take(7))[0]
            f = dict(cmd=cmd, meaning={1: "on", 2: "off"}.get(cmd, "?"))
        elif kind == 23:
            hdr_flags, n = struct.unpack(">BH", await take(3))
            body = await take(n)
            f = self.event2(hdr_flags, body)
        elif kind == 26:
            n = struct.unpack(">xH", await take(3))[0]
            p = await take(n)
            f["payload"] = p.hex()
            if len(p) >= 4:
                idlen = struct.unpack(">H", p[2:4])[0]
                f["version"] = struct.unpack(">H", p[0:2])[0]
                f["input_source"] = p[4:4 + idlen].rstrip(b"\0").decode("utf-8", "replace")
        elif kind in (28, 29, 22, 25):
            n = struct.unpack(">xH", await take(3))[0]
            f["payload"] = (await take(n)).hex()
        elif kind == 31:
            h = await take(15)
            flags = h[1]
            session, ulen, n = struct.unpack(">III", h[3:15])
            data = await take(n)
            f = dict(flags=flags, promises=bool(flags & 1), session=session,
                     uncompressed_len=ulen, compressed_len=n)
            try:
                # The viewer sync-flushes and never ends the stream, so zlib.decompress() fails.
                plain = zlib.decompressobj().decompress(data)
                f["plain_len"] = len(plain)
                f["plain_head"] = hx(plain, 512)
                f["utis"] = sorted({s.decode() for s in _strings(plain) if b"." in s})[:40]
            except zlib.error as e:
                f["zlib_error"] = str(e)
        elif kind == 33:
            n = struct.unpack(">xH", await take(3))[0]
            b = await take(n)
            if n >= 0x3E:
                be32 = lambda o: struct.unpack(">I", b[o - 4:o])[0]
                feats = b[0x22 - 4:0x42 - 4]
                f = dict(version=struct.unpack(">H", b[0:2])[0], app_id=be32(6),
                         app_version=[be32(0x0A + 4 * i) for i in range(3)],
                         os_version=[be32(0x16 + 4 * i) for i in range(3)],
                         feature_bits=[i for i in range(256) if feats[i // 8] & (0x80 >> (i % 8))],
                         trailing=b[0x42 - 4:].hex())
        elif kind in (7, 10):
            await take(3)
        elif kind == 8:
            await take(9)
        elif kind in (13, 14):
            await take(7)
        elif kind == 12:
            h = await take(5)
            await take(struct.unpack(">H", h[3:5])[0])
        elif kind == 32:
            h = await take(15)
            await take(struct.unpack(">I", h[11:15])[0])
        elif kind == 34:
            await take(struct.unpack(">xI", await take(5))[0])
        elif kind == 36:
            h = await take(10)
            await take(struct.unpack("<H", h[8:10])[0])
        elif kind == 37:
            h = await take(16)
            await take(struct.unpack("<H", h[14:16])[0])
        elif kind == 100:
            pass
        else:
            # Unknown type: the length is unknowable, so the stream is out of sync from here on.
            self.ev("unknown_message", type=kind, raw=raw.hex(),
                    note="length unknown, stream out of sync; following bytes dumped raw")
            while True:
                chunk = await rd.read(65536)
                if not chunk:
                    raise asyncio.IncompleteReadError(b"", None)
                self.ev("raw_after_unknown", raw=chunk.hex())
        name = MSG_NAMES.get(kind)
        self.ev("msg", quiet=quiet, type=kind, name=name or "known-length-but-undecoded",
                **f, raw=hx(raw, None if name is None or len(raw) <= 4096 else 4096))

        if kind == 31 and f.get("promises") and self.cfg.clipboard_pull:
            # MiscStateChange 3: "server pasteboard needs the viewer's data"
            await self.send(bytes([20, 0, 0, 4, 0, 1, 0, 3]))
            self.ev("sent_misc_state_change", state=3)

    def event_block(self, flags, enc):
        f = dict(flags=flags, block_encrypted=enc.hex())
        plain = None
        if self.key:
            plain = aes_ecb_decrypt(self.key, enc)
            f["block_plain"] = plain.hex()
            f["decrypted_with"] = "dh-session-key"
        else:
            plain = enc
            f["decrypted_with"] = "none (no session key for this security type; shown as sent)"
        d = decode_block(plain, flags)
        if d is None:
            f["decode"] = "failed: bytes 0 and 10 are not 0x00/0xff"
        else:
            f.update(d)
        return f

    def event2(self, hdr_flags, body):
        f = dict(hdr_flags=hdr_flags, has_timestamp=bool(hdr_flags & 1), body=body.hex())
        if len(body) < 4:
            return f
        sub = struct.unpack(">H", body[2:4])[0]
        f["subtype"] = sub
        f["subtype_name"] = EVENT2_NAMES.get(sub, "?")
        f["body_head"] = body[0:2].hex()
        if sub == 11 and len(body) >= 54:
            lx, ly = struct.unpack(">hh", body[4:8])
            fx, fy = struct.unpack(">ii", body[10:18])
            px, py = struct.unpack(">ii", body[22:30])
            phase, momentum, count, flags = struct.unpack(">IIiI", body[34:50])
            x, y = struct.unpack(">HH", body[50:54])
            f.update(lines_x=lx, lines_y=ly, fixed_x=fx, fixed_y=fy, point_x=px, point_y=py,
                     scroll_phase=phase, momentum_phase=momentum, scroll_count=count,
                     scroll_flags=flags, x=x, y=y)
        elif sub == 12 and len(body) >= 22:
            f["byte4"] = body[4]
            f.update(self.event_block(body[5], body[6:22]))
            if hdr_flags & 1 and len(body) >= 30:
                f["timestamp"] = struct.unpack(">Q", body[22:30])[0]
        return f

    async def run(self):
        peer = self.wr.get_extra_info("peername")
        self.ev("connection_open", peer=str(peer), variant=self.cfg.variant,
                server_version="RFB 003.%03d" % self.cfg.version)
        frames = None
        try:
            if not await self.handshake():
                self.ev("login_failed_or_stopped")
                await asyncio.sleep(0.5)
                return
            self.ev("login_complete")
            frames = asyncio.ensure_future(self.frame_loop())
            while True:
                await self.read_message()
        except asyncio.IncompleteReadError as e:
            self.ev("connection_closed_by_client", partial=e.partial.hex() if e.partial else "")
        except (ConnectionError, OSError) as e:
            self.ev("connection_error", error=repr(e))
        except Exception as e:  # keep the probe alive, but record what broke
            self.ev("probe_error", error=repr(e))
        finally:
            if frames:
                frames.cancel()
            try:
                self.wr.close()
            except Exception:
                pass


def _strings(b, minlen=6):
    out, cur = [], bytearray()
    for c in b:
        if 32 <= c < 127:
            cur.append(c)
        else:
            if len(cur) >= minlen:
                out.append(bytes(cur))
            cur = bytearray()
    if len(cur) >= minlen:
        out.append(bytes(cur))
    return out


async def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=5900)
    ap.add_argument("--types", default="36,30,2,1", help="security types to offer, in order")
    ap.add_argument("--version", type=int, default=889, help="RFB minor version to announce (889 or 888)")
    ap.add_argument("--cmds", default=",".join(map(str, DEFAULT_CMDS)),
                    help="client message types advertised in the ServerInit bitmap")
    ap.add_argument("--name", default="ennyn-probe")
    ap.add_argument("--variant", default="", help="label written into the log")
    ap.add_argument("--log", default="", help="JSON-lines log file (appended)")
    ap.add_argument("--selection-timeout", type=float, default=0,
                    help="experiment: if the client sends no selection byte within N seconds, "
                         "continue as if it picked the first offered type (0 = wait forever)")
    ap.add_argument("--no-clipboard-pull", dest="clipboard_pull", action="store_false",
                    help="do not ask the viewer for data when it sends clipboard promises")
    cfg = ap.parse_args()
    cfg.types = [int(t) for t in cfg.types.split(",") if t]
    cfg.cmds = sorted({int(t) for t in cfg.cmds.split(",") if t})
    if any(t in (2, 30, 31, 32) for t in cfg.types):
        _ciphers()
    log = Log(cfg.log)
    counter = [0]

    async def on_conn(rd, wr):
        counter[0] += 1
        await Session(rd, wr, cfg, log, counter[0]).run()

    server = await asyncio.start_server(on_conn, cfg.bind, cfg.port)
    log.write(0, "listening", bind=cfg.bind, port=cfg.port, types=cfg.types, variant=cfg.variant,
              version=cfg.version, cmds=cfg.cmds)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
