# SPDX-License-Identifier: MIT
#
# Windows built with plain core requests, and reading the screen back with
# GetImage.

import struct
import time

import pytest
from xclient import RawX11Connection, X11Error

X_CREATE_WINDOW = 1
X_MAP_WINDOW = 8
X_UNMAP_WINDOW = 10
X_CONFIGURE_WINDOW = 12
X_CHANGE_PROPERTY = 18
X_CREATE_GC = 55
X_POLY_FILL_RECTANGLE = 70
X_GET_IMAGE = 73
X_GET_INPUT_FOCUS = 43
X_CREATE_COLORMAP = 78

CW_BACK_PIXEL = 0x0002
CW_BORDER_PIXEL = 0x0008
CW_COLORMAP = 0x2000
CONFIG_X = 0x1
CONFIG_STACK_MODE = 0x40
ABOVE = 0
XA_CARDINAL = 6
Z_PIXMAP = 2

COMPOSITE_REDIRECT_SUBWINDOWS = 2
COMPOSITE_REDIRECT_MANUAL = 1

ROOT_BG = 0x000000  # -br: black root background
RED = 0xFF0000
GREEN = 0x00FF00
BLUE = 0x0000FF


def _pad(b):
    return b + b"\0" * (-len(b) % 4)


class Client:
    def __init__(self, xserver):
        self.c = RawX11Connection(xserver.display_num)
        self.root = self.c.root_window

    def req(self, opcode, data1, body):
        body = _pad(body)
        return self.c.send_request(struct.pack("<BBH", opcode, data1, 1 + len(body) // 4) + body)

    def sync(self):
        """Round trip; returns the error codes received meanwhile."""
        seq = self.req(X_GET_INPUT_FOCUS, 0, b"")
        errs = []
        while True:
            r = self.c.recv_response(timeout=5.0)
            assert r is not None, "no reply"
            if isinstance(r, X11Error):
                errs.append(r.error_code)
            elif r.response_type == 1 and r.sequence == seq:
                return errs

    def window(self, x, y, w, h, pixel, depth=0, visual=0, colormap=0):
        wid = self.c.alloc_id()
        mask = CW_BACK_PIXEL | CW_BORDER_PIXEL
        values = [pixel, 0]
        if colormap:
            mask |= CW_COLORMAP
            values.append(colormap)
        body = struct.pack("<IIhhHHHHII", wid, self.root, x, y, w, h, 0, 1, visual, mask)
        body += struct.pack(f"<{len(values)}I", *values)
        self.req(X_CREATE_WINDOW, depth, body)
        return wid

    def map(self, wid):
        self.req(X_MAP_WINDOW, 0, struct.pack("<I", wid))

    def unmap(self, wid):
        self.req(X_UNMAP_WINDOW, 0, struct.pack("<I", wid))

    def move(self, wid, x):
        self.req(X_CONFIGURE_WINDOW, 0, struct.pack("<IHxxi", wid, CONFIG_X, x))

    def raise_(self, wid):
        self.req(X_CONFIGURE_WINDOW, 0, struct.pack("<IHxxI", wid, CONFIG_STACK_MODE, ABOVE))

    def opacity(self, wid, value):
        atom = self.c.intern_atom("_NET_WM_WINDOW_OPACITY")
        body = struct.pack("<IIIBxxxI", wid, atom, XA_CARDINAL, 32, 1) + struct.pack("<I", value)
        self.req(X_CHANGE_PROPERTY, 0, body)

    def fill(self, wid, pixel, x, y, w, h):
        gc = self.c.alloc_id()
        self.req(X_CREATE_GC, 0, struct.pack("<IIII", gc, wid, 0x4, pixel))  # GCForeground
        self.req(X_POLY_FILL_RECTANGLE, 0, struct.pack("<IIhhHH", wid, gc, x, y, w, h))

    def pixel(self, x, y):
        """RGB of one pixel of the root window, as the screen shows it."""
        self.sync()
        seq = self.req(X_GET_IMAGE, Z_PIXMAP, struct.pack("<IhhHHI", self.root, x, y, 1, 1, 0xFFFFFFFF))
        while True:
            r = self.c.recv_response(timeout=5.0)
            assert r is not None
            assert not isinstance(r, X11Error), r
            if r.response_type == 1 and r.sequence == seq:
                return struct.unpack_from("<I", r.data, 32)[0] & 0xFFFFFF

    def argb_visual(self):
        """(visual, colormap) of a depth-32 TrueColor visual."""
        setup_visual = self._find_depth32_visual()
        if not setup_visual:
            pytest.skip("no depth-32 visual")
        cmap = self.c.alloc_id()
        self.req(X_CREATE_COLORMAP, 0, struct.pack("<III", cmap, self.root, setup_visual))
        return setup_visual, cmap

    def _find_depth32_visual(self):
        # QueryTree is not enough; ask the server for the visuals through a
        # fresh connection setup parse (xclient keeps only the root visual)
        return _depth32_visual(self.c)


def _depth32_visual(conn):
    import socket

    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(f"/tmp/.X11-unix/X{conn.display_num}")
    s.sendall(struct.pack("<BxHHHHxx", 0x6C, 11, 0, 0, 0))
    hdr = b""
    while len(hdr) < 8:
        hdr += s.recv(8 - len(hdr))
    n = struct.unpack_from("<H", hdr, 6)[0] * 4
    data = b""
    while len(data) < n:
        data += s.recv(n - len(data))
    s.close()
    vendor_len, _, nscreens, nformats = struct.unpack_from("<HHBB", data, 16)
    off = 32 + ((vendor_len + 3) & ~3) + 8 * nformats
    ndepths = data[off + 39]
    off += 40
    for _ in range(ndepths):
        depth, nvis = data[off], struct.unpack_from("<H", data, off + 2)[0]
        off += 8
        for v in range(nvis):
            vid, cls = struct.unpack_from("<IB", data, off + 24 * v)
            if depth == 32 and cls == 4:  # TrueColor
                return vid
        off += 24 * nvis
    return 0


def _near(got, want, tol=2):
    return all(abs(((got >> s) & 0xFF) - ((want >> s) & 0xFF)) <= tol for s in (16, 8, 0))
