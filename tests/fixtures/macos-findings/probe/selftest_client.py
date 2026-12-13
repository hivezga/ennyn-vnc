import hashlib, os, socket, struct, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import probe
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

port = int(sys.argv[1])

def rx(s, n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c:
            raise EOFError(b.hex())
        b += c
    return b

def run(sel):
    s = socket.create_connection(("127.0.0.1", port))
    assert rx(s, 12) == b"RFB 003.889\n"
    s.sendall(b"RFB 003.889\n")
    n = rx(s, 1)[0]
    types = list(rx(s, n))
    s.sendall(bytes([sel]))
    key = None
    if sel == 2:
        ch = rx(s, 16)
        s.sendall(probe.vnc_des_response(b"ennyntst", ch))
    elif sel == 30:
        g, klen = struct.unpack(">HH", rx(s, 4))
        p = int.from_bytes(rx(s, klen), "big"); y = int.from_bytes(rx(s, klen), "big")
        x = int.from_bytes(os.urandom(klen), "big")
        key = hashlib.md5(pow(y, x, p).to_bytes(klen, "big")).digest()
        cred = b"ennyn-test".ljust(64, b"\0") + b"ennyn-test-pw".ljust(64, b"\0")
        e = Cipher(algorithms.AES(key), modes.ECB()).encryptor()
        s.sendall(e.update(cred) + e.finalize() + pow(g, x, p).to_bytes(klen, "big"))
    elif sel == 36:
        s.sendall(struct.pack(">I", 5) + b"hello")
        print(sel, "srp reply", rx(s, 5).hex()); return
    assert struct.unpack(">I", rx(s, 4))[0] == 0, "auth failed"
    s.sendall(b"\x81")
    hdr = rx(s, 24)
    w, h = struct.unpack(">HH", hdr[:4]); nlen = struct.unpack(">I", hdr[20:24])[0]
    field = rx(s, nlen)
    print(sel, "types", types, "size", w, h, "bitmap", field[6:22].hex(), "name", field[22:])
    # messages: SetEncodings, full update request, key event, encrypted event, event2 scroll-ish, viewer info
    s.sendall(struct.pack(">BxHii", 2, 2, 6, -223))
    s.sendall(struct.pack(">BBHHHH", 3, 0, 0, 0, 1920, 1080))
    t, nrect = struct.unpack(">BxH", rx(s, 4))
    x_, y_, w_, h_, enc = struct.unpack(">HHHHi", rx(s, 12))
    data = rx(s, w_ * h_ * 4)
    print("  frame", t, nrect, w_, h_, enc, len(data))
    s.sendall(struct.pack(">BBxxI", 4, 1, 0xff0d))
    block = bytes([0xff, 1, 0, 0, 0, 0x61]) + bytes(8) + struct.pack(">H", 0)
    if key:
        e = Cipher(algorithms.AES(key), modes.ECB()).encryptor(); block = e.update(block) + e.finalize()
    s.sendall(bytes([16, 1]) + block)
    s.sendall(bytes([26, 0, 0, 6, 0, 1, 0, 2]) + b"us")
    s.sendall(struct.pack(">BBHHHH", 3, 1, 0, 0, 1920, 1080))
    t, nrect = struct.unpack(">BxH", rx(s, 4))
    print("  incremental rects", nrect)
    s.sendall(bytes([99, 1, 2, 3]))
    s.close()

for sel in (1, 2, 30, 36):
    run(sel)
