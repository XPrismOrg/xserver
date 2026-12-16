#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Protocol fuzzer for WX11, see README.md.

Starts an Xvfb and a wx11 of its own. Wayland clients show windows and popups
and then send random requests; an X client sends input and messages to their
windows. Looks for crashes, panics, hangs and memory that keeps growing."""

import argparse
import array
import collections
import os
import random
import select
import signal
import socket
import struct
import subprocess
import sys
import time
import traceback
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "pyxtest"))
from xclient import RawX11Connection  # noqa: E402
from ximserver import XimServer  # noqa: E402

PROTOCOLS = ("xdg-shell", "linux-dmabuf-v1", "linux-dmabuf-unstable-v1", "primary-selection-unstable-v1",
             "xdg-output-unstable-v1", "security-context-v1", "pointer-constraints-unstable-v1",
             "relative-pointer-unstable-v1", "viewporter", "fractional-scale-v1", "text-input-unstable-v3",
             "idle-inhibit-unstable-v1")
Arg = collections.namedtuple("Arg", "name type interface null enum")
Message = collections.namedtuple("Message", "name args since destructor")


class Schema:
    def __init__(self, wayland, protocols):
        self.requests, self.events, self.enums = {}, {}, {}
        files = [Path(wayland)]
        files += sorted(f for f in Path(protocols).rglob("*.xml") if f.stem in PROTOCOLS)
        for f in files:
            for i in ET.parse(f).getroot().iter("interface"):
                name = i.get("name")
                self.requests[name] = [self._message(m) for m in i.findall("request")]
                self.events[name] = [self._message(m) for m in i.findall("event")]
                for e in i.findall("enum"):
                    self.enums[name + "." + e.get("name")] = [int(v.get("value"), 0)
                                                             for v in e.findall("entry")]

    @staticmethod
    def _message(m):
        args = []
        for a in m.findall("arg"):
            if a.get("type") == "new_id" and not a.get("interface"):    # wl_registry.bind
                args += [Arg("interface", "string", None, False, None),
                         Arg("version", "uint", None, False, None)]
            args.append(Arg(a.get("name"), a.get("type"), a.get("interface"),
                            a.get("allow-null") == "true", a.get("enum")))
        return Message(m.get("name"), args, int(m.get("since", 1)), m.get("type") == "destructor")


def memfd(size):
    fd = os.memfd_create("wlfuzz")
    os.ftruncate(fd, size)
    return fd


class Gone(Exception):
    """wx11 closed the connection: normal after a protocol error"""


class Client:
    def __init__(self, path, schema, rng):
        self.schema, self.rng = schema, rng
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(10)
        self.sock.connect(path)
        self.objects = {1: ("wl_display", 1)}
        self.next, self.globals, self.serials = 2, {}, [0]
        self.buffer, self.configured, self.done = b"", {}, set()
        self.error, self.fds = None, []

    def close(self):
        self.sock.close()
        for fd in self.fds:
            os.close(fd)
        self.fds = []

    def new(self, interface, version):
        i, self.next = self.next, self.next + 1
        self.objects[i] = (interface, version)
        return i

    def send(self, obj, opcode, fmt="", *args, fds=()):
        """fmt: i(nt), s(tring), a(rray)"""
        body = b""
        for f, a in zip(fmt, args):
            if f == "i":
                body += struct.pack("=I", a & 0xFFFFFFFF)
            elif a is None:
                body += struct.pack("=I", 0)
            else:
                data = a + b"\0" if f == "s" else a
                body += struct.pack("=I", len(data)) + data + b"\0" * (-len(data) % 4)
        data = struct.pack("=IHH", obj, opcode, 8 + len(body)) + body
        anc = [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", fds))] if fds else []
        try:
            while data:
                n = self.sock.sendmsg([data], anc)
                data, anc = data[n:], []
        except socket.timeout:
            raise
        except OSError as e:
            raise Gone from e

    def read(self, wait=0.0):
        """handle what has come; False if nothing did"""
        while True:
            if not select.select([self.sock], [], [], wait)[0]:
                return False
            try:
                data, fds, _, _ = socket.recv_fds(self.sock, 65536, 64)
            except OSError as e:
                raise Gone from e
            for fd in fds:
                os.close(fd)
            if not data:
                raise Gone
            self.buffer += data
            while len(self.buffer) >= 8:
                obj, opcode, size = struct.unpack_from("=IHH", self.buffer)
                if size < 8 or len(self.buffer) < size:
                    break
                body, self.buffer = self.buffer[8:size], self.buffer[size:]
                self._event(obj, opcode, body)
            return True

    def _event(self, obj, opcode, body):
        interface, version = self.objects.get(obj, (None, 0))
        if interface is None:
            return
        event, at, values = self.schema.events[interface][opcode], 0, []
        for a in event.args:
            if a.type == "fd":
                continue
            v = struct.unpack_from("=I", body, at)[0]
            at += 4
            if a.type in ("string", "array"):
                values.append(body[at:at + v].rstrip(b"\0"))
                at += (v + 3) & ~3
                continue
            if a.type == "new_id":
                self.objects[v] = (a.interface, version)
            if a.name == "serial":
                self.serials = self.serials[-20:] + [v]
            values.append(v)
        if interface == "wl_display":
            if event.name == "error":
                self.error = values[2]
            else:
                self.objects.pop(values[0], None)
        elif interface == "wl_registry" and event.name == "global":
            self.globals[values[1].decode()] = (values[0], values[2])
        elif interface == "xdg_surface":
            self.configured[obj] = values[0]
        elif interface == "wl_callback":
            self.done.add(obj)

    def sync(self):
        cb = self.new("wl_callback", 1)
        self.send(1, 0, "i", cb)
        end = time.monotonic() + 10
        while cb not in self.done:
            if time.monotonic() > end:
                raise socket.timeout
            self.read(0.2)

    def bind(self, interface, registry=2):
        name, version = self.globals[interface]
        i = self.new(interface, version)
        self.send(registry, 0, "isii", name, interface.encode(), version, i)
        return i

    def shm_buffer(self, shm, w, h, fmt=0, stride=None, offset=0, size=None, real=None):
        stride = w * 4 if stride is None else stride
        size = max(1, offset + stride * h) if size is None else size
        fd = memfd(size if real is None else real)
        pool, buf = self.new("wl_shm_pool", 1), self.new("wl_buffer", 1)
        self.send(shm, 0, "ii", pool, size, fds=(fd,))
        os.close(fd)
        self.send(pool, 0, "iiiiii", buf, offset, w, h, stride, fmt)
        return buf

    def setup(self):
        """what an application does: a window, a subsurface and maybe a popup"""
        rng = self.rng
        self.new("wl_registry", 1)
        self.send(1, 1, "i", 2)
        self.sync()
        self.g = {n: self.bind(n) for n in self.globals if n in self.schema.requests}
        seat = self.g["wl_seat"]
        for opcode, kind in enumerate(("wl_pointer", "wl_keyboard", "wl_touch")):
            if opcode < 2:
                self.send(seat, opcode, "i", self.new(kind, self.objects[seat][1]))
        for manager, device in (("wl_data_device_manager", "wl_data_device"),
                                ("zwp_primary_selection_device_manager_v1",
                                 "zwp_primary_selection_device_v1")):
            if manager in self.g:
                self.send(self.g[manager], 1, "ii", self.new(device, 3), seat)
        self.window()
        if rng.random() < 0.5:
            self.popup()
        if rng.random() < 0.5 and "zwp_pointer_constraints_v1" in self.g:
            self.lock()

    def surface(self):
        s = self.new("wl_surface", self.objects[self.g["wl_compositor"]][1])
        self.send(self.g["wl_compositor"], 0, "i", s)
        return s

    def show(self, surface, xdg):
        self.send(surface, 6)                                       # commit
        end = time.monotonic() + 10
        while xdg not in self.configured:
            if time.monotonic() > end:
                raise socket.timeout
            self.read(0.2)
        self.send(xdg, 4, "i", self.configured[xdg])                # ack_configure
        buf = self.shm_buffer(self.g["wl_shm"], self.rng.randrange(1, 200),
                              self.rng.randrange(1, 200), self.rng.randrange(2))
        self.send(surface, 1, "iii", buf, 0, 0)
        self.send(surface, 6)

    def window(self):
        self.parent = self.surface()
        self.xdg = self.new("xdg_surface", 1)
        self.send(self.g["xdg_wm_base"], 2, "ii", self.xdg, self.parent)
        top = self.new("xdg_toplevel", self.objects[self.g["xdg_wm_base"]][1])
        self.send(self.xdg, 1, "i", top)
        self.send(top, 2, "s", b"wlfuzz")
        self.show(self.parent, self.xdg)
        child = self.surface()
        self.send(self.g["wl_subcompositor"], 1, "iii", self.new("wl_subsurface", 1), child, self.parent)
        buf = self.shm_buffer(self.g["wl_shm"], 30, 20, 0)
        self.send(child, 1, "iii", buf, 0, 0)
        self.send(child, 6)
        self.send(self.parent, 6)

    def lock(self):
        """as a game does: lock or confine the pointer, and read its motion"""
        pointer = next(i for i, (n, _) in self.objects.items() if n == "wl_pointer")
        self.send(self.g["zwp_relative_pointer_manager_v1"], 1, "ii",
                  self.new("zwp_relative_pointer_v1", 1), pointer)
        opcode = self.rng.choice((1, 2))
        kind = ("zwp_locked_pointer_v1", "zwp_confined_pointer_v1")[opcode - 1]
        self.send(self.g["zwp_pointer_constraints_v1"], opcode, "iiiii", self.new(kind, 1),
                  self.parent, pointer, 0, self.rng.choice((1, 2)))

    def popup(self):
        pos = self.new("xdg_positioner", self.objects[self.g["xdg_wm_base"]][1])
        self.send(self.g["xdg_wm_base"], 1, "i", pos)
        self.send(pos, 1, "ii", 50, 40)
        self.send(pos, 2, "iiii", 1, 1, 10, 10)
        s = self.surface()
        xdg = self.new("xdg_surface", 1)
        self.send(self.g["xdg_wm_base"], 2, "ii", xdg, s)
        pop = self.new("xdg_popup", self.objects[self.g["xdg_wm_base"]][1])
        self.send(xdg, 2, "iii", pop, self.xdg, pos)
        self.show(s, xdg)

    FATAL = {("wl_shm_pool", "create_buffer"), ("wl_shm_pool", "resize"), ("wl_shm", "create_pool"),
             ("xdg_wm_base", "get_xdg_surface"), ("xdg_surface", "get_toplevel"), ("xdg_surface", "get_popup"),
             ("xdg_surface", "ack_configure"), ("wl_subcompositor", "get_subsurface"),
             ("xdg_surface", "set_window_geometry"), ("wl_surface", "set_buffer_scale"),
             ("zwp_linux_buffer_params_v1", "create"), ("zwp_linux_buffer_params_v1", "create_immed"),
             ("zwp_linux_buffer_params_v1", "add"), ("wp_security_context_v1", "commit"),
             ("zwp_pointer_constraints_v1", "lock_pointer"), ("zwp_pointer_constraints_v1", "confine_pointer"),
             ("wl_subsurface", "place_above"), ("wl_subsurface", "place_below")}
    NUMBERS = (0, 1, 2, 3, 4, 7, 16, 31, 64, 100, 255, 256, 640, 1000, 32766, 32767, 32768, 65535, 65536,
               0x3FFFFFFF, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFF, 0xFFFFFFFE, 0xFFFF8000)

    def number(self, small=False):
        r = self.rng.random()
        if r < (0.75 if small else 0.4):
            return self.rng.randrange(0, 200)
        if r < 0.5:
            return -self.rng.randrange(1, 200) & 0xFFFFFFFF
        return self.rng.choice(self.NUMBERS) if r < 0.95 else self.rng.getrandbits(32)

    def random_request(self):
        rng = self.rng
        obj = rng.choice(list(self.objects))
        interface, version = self.objects[obj]
        if interface == "wl_display" or (interface == "wl_registry" and rng.random() < 0.9):
            return
        if rng.random() < 0.08:
            return self.window() if rng.random() < 0.3 else self.random_buffer()
        requests = self.schema.requests[interface]
        usable = [n for n, r in enumerate(requests)
                  if r.since <= version
                  and (not r.destructor or (obj not in self.g.values() and rng.random() < 0.1))]
        if not usable:
            return
        opcode = rng.choice(usable)
        # most of these end the connection, which then tries nothing else
        if (interface, requests[opcode].name) in self.FATAL and rng.random() < 0.9:
            return
        request, fmt, args, fds = requests[opcode], "", [], []
        for a in request.args:
            kind = "i"
            if a.type == "new_id":
                value = self.new(a.interface or "wl_callback", version)
            elif a.type == "object":
                live = [i for i, (n, _) in self.objects.items() if n == a.interface or not a.interface]
                value = rng.choice(live) if live else 0
                if a.null and rng.random() < 0.2:
                    value = 0
                elif rng.random() < 0.01:
                    value = rng.choice(list(self.objects))
                if value == 0 and not a.null:
                    return
            elif a.type == "fd":
                fds.append(memfd(rng.choice((0, 1, 100, 4096, 65536))))
                continue
            elif a.type in ("string", "array"):
                kind = a.type[0]
                value = rng.choice((b"", b"text/plain", b"text/plain;charset=utf-8", b"image/png",
                                    b"text/uri-list", b"UTF8_STRING", b"TARGETS", b"a\xc3\xa9\xe2\x82\xac",
                                    b"x" * rng.choice((1, 100, 3000)), b"\x01\n\x1b[0m"))
                if a.null and rng.random() < 0.2:
                    value = None
            elif a.name == "serial":
                value = rng.choice(self.serials) if rng.random() < 0.9 else self.number()
            elif a.enum and rng.random() < 0.95:
                name = a.enum if "." in a.enum else interface + "." + a.enum
                value = rng.choice(self.schema.enums.get(name, [0]))
            elif request.name == "attach" and rng.random() < 0.95:
                value = 0           # the position: only allowed in old versions
            elif a.type == "fixed":
                value = self.number() * 256
            else:
                value = self.number(small=a.name in ("width", "height", "scale", "version"))
            fmt += kind
            args.append(value)
        try:
            self.send(obj, opcode, fmt, *args, fds=fds)
        finally:
            for fd in fds:
                os.close(fd)
        if request.destructor:
            self.objects.pop(obj, None)

    def random_buffer(self):
        """attach a buffer that may be odd, or larger than its file"""
        rng = self.rng
        w, h = rng.choice(((1, 1), (3, 500), (700, 2), (64, 64), (1, 32767), (32767, 1), (1500, 1500)))
        kw = {}
        if rng.random() < 0.2:
            size = w * h * 4
            kw["real"], kw["size"] = rng.choice((0, 1, size // 2)), size
        buf = self.shm_buffer(self.g["wl_shm"], w, h, rng.randrange(2), **kw)
        s = rng.choice([i for i, (n, _) in self.objects.items() if n == "wl_surface"] or [0])
        if s:
            self.send(s, 1, "iii", buf, 0, 0)
            if self.objects[s][1] >= 4 and rng.random() < 0.5:
                self.send(s, 9, "iiii", *(self.number() for _ in range(4)))
            self.send(s, 6)


class XSide:
    """input, and the messages other X clients may send to wx11's windows"""

    def __init__(self, display, rng):
        self.rng = rng
        self.conn = RawX11Connection(display)
        self.xtest = self._extension(b"XTEST")
        names = ("WM_PROTOCOLS", "WM_DELETE_WINDOW", "WM_TAKE_FOCUS", "_NET_WM_PING", "_NET_WM_STATE",
                 "XdndEnter", "XdndPosition", "XdndLeave", "XdndDrop", "XdndStatus", "XdndFinished",
                 "XdndSelection", "XdndTypeList", "XdndActionCopy", "XdndAware", "CLIPBOARD", "TARGETS",
                 "MULTIPLE", "TIMESTAMP", "INCR", "UTF8_STRING", "text/plain", "WM_STATE")
        self.atoms = [1, 4, 31, 6] + [self.conn.intern_atom(n) for n in names]      # PRIMARY ATOM STRING..
        self.own = self.conn.create_window()
        # an input method (zwp_text_input_v3); half of them go mad
        self.im = XimServer(display, sync=rng.choice((0, 1, 3)), styles=(rng.choice((0x402, 0x404, 0x408)),))
        if rng.random() < 0.5:
            self.im.mangle = self.mangle

    def mangle(self, message):
        rng, data = self.rng, bytearray(message)
        if rng.random() < 0.15:
            for _ in range(rng.randrange(1, 4)):
                data[rng.randrange(len(data))] = rng.choice((0, 1, 2, 0x1B, 0x7F, 0xFF, rng.randrange(256)))
        if rng.random() < 0.03:
            del data[rng.randrange(4, len(data) + 1):]
        return bytes(data)

    def input_method(self):
        """answer what was sent to it, and say something unasked"""
        rng, im = self.rng, self.im
        for _ in range(50):
            if not im.waiting and not select.select([im.c.sock], [], [], 0)[0]:
                break
            im.poll(0)
        im.heard.clear()
        if im.clients and rng.random() < 0.3:
            win, ic = rng.choice(im.clients), rng.randrange(0, 4)
            what, text = rng.randrange(5), rng.choice((b"", b"abc", b"\x1b%G\xc5\xbc\x1b%@", b"x" * 5000, b"\0"))
            if what == 0:
                im.commit(win, ic, text)
            elif what == 1:
                im.preedit(win, ic, text, rng.randrange(-2, 9), rng.randrange(-2, 9), rng.randrange(-2, 9))
            elif what == 2:
                event = struct.pack("<BBH6IhhhhHBx", rng.choice((2, 3, 0, 33)), rng.randrange(256), 0, 1,
                                    self.conn.root_window, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)
                im.send(win, 60, (struct.pack("<HHHH", 1, ic, 1, 0) + event)[:40])
            else:
                im.send(win, rng.randrange(90), rng.randbytes(rng.randrange(0, 40)))

    def _extension(self, name):
        body = struct.pack("<Hxx", len(name)) + name + b"\0" * (-len(name) % 4)
        self._reply(struct.pack("<BxH", 98, 1 + len(body) // 4) + body)
        return self.last.data[9]

    def _reply(self, request):
        seq = self.conn.send_request(request)
        while True:
            r = self.conn.recv_response(timeout=10)
            if r is None:
                raise socket.timeout
            if getattr(r, "sequence", None) == seq and getattr(r, "response_type", 1) == 1:
                self.last = r
                return r

    def windows(self):
        r = self._reply(struct.pack("<BxHI", 15, 2, self.conn.root_window))
        n = struct.unpack_from("<H", r.data, 16)[0]
        return list(struct.unpack_from(f"<{n}I", r.data, 32))

    def value(self):
        r = self.rng.random()
        if r < 0.5:
            return self.rng.choice(self.atoms)
        if r < 0.7:
            return self.own
        return self.rng.choice(Client.NUMBERS) if r < 0.9 else self.rng.getrandbits(32)

    def act(self):
        rng, send = self.rng, self.conn.send_request
        win = rng.choice(self.windows() or [self.own])
        what = rng.randrange(8)
        self.input_method()
        if rng.random() < 0.03:                         # the desktop's scale: RESOURCE_MANAGER
            text = b"Xft.dpi: %s\n" % rng.choice((b"96", b"120", b"144", b"192", b"1000", b"-1", b"nan", b"x"))
            body = text + b"\0" * (-len(text) % 4)
            send(struct.pack("<BBHIIIBxxxI", 18, 0, 6 + len(body) // 4, self.conn.root_window, 23, 31, 8,
                             len(text)) + body)
        elif what <= 2:
            if what == 0:
                send(struct.pack("<BxHIIhhHHhh", 41, 6, 0, win, 0, 0, 0, 0,
                                 rng.randrange(-5, 150), rng.randrange(-5, 150)))       # WarpPointer
                if rng.random() < 0.5:          # a pointer lock needs the focus too
                    send(struct.pack("<BBHII", 42, 1, 3, win, 0))
                send(struct.pack("<BBHBBxxIIxxxxxxxxhhxxxxxxxx", self.xtest, 2, 9, 6, 1, 0, 0,
                                 rng.randrange(-40, 40), rng.randrange(-40, 40)))       # relative motion
            else:
                kind = rng.choice(((4, 5), (4, 4), (5, 5), (2, 3)))
                for t in kind:
                    detail = rng.randrange(1, 8) if t in (4, 5) else rng.randrange(8, 120)
                    send(struct.pack("<BBHBBxxIIxxxxxxxxhhxxxxxxxx", self.xtest, 2, 9, t, detail, 0,
                                     self.conn.root_window, 0, 0))                      # FakeInput
        elif what == 3:
            send(struct.pack("<BBHII", 42, 1, 3, win, 0))                               # SetInputFocus
        elif what == 4:
            mask, values = rng.choice(((1, 1), (2, 1), (4, 1), (8, 1), (12, 2), (15, 4))), []
            # (an ARGB window of 32767x32767 is a picture of 4 GB)
            values = [rng.choice((0, 1, 50, 300, 4000)) if i else rng.randrange(-50, 200) & 0xFFFFFFFF
                      for i in range(mask[1])]
            send(struct.pack(f"<BxHIHxx{len(values)}I", 12, 3 + len(values), win, mask[0], *values))
        elif what == 5:
            for _ in range(rng.randrange(1, 5)):                                        # ClientMessage
                ev = struct.pack("<BBHII5I", 33, 32, 0, win, rng.choice(self.atoms),
                                 *(self.value() for _ in range(5)))
                send(struct.pack("<BBHII", 25, 0, 11, win, 0) + ev)
        elif what == 6:                                 # SelectionRequest, -Notify, -Clear, PropertyNotify
            t = rng.choice((30, 31, 29, 28))
            ev = struct.pack("<BxH7I", t, 0, *(self.value() for _ in range(7)))
            send(struct.pack("<BBHII", 25, 0, 11, win, 0) + ev)
        else:
            if rng.random() < 0.5:                                                      # ChangeProperty
                data = struct.pack("<8I", *(self.value() for _ in range(8)))[:rng.choice((0, 4, 32))]
                send(struct.pack("<BBHIIIBxxxI", 18, 0, 6 + len(data) // 4, rng.choice((win, self.own)),
                                 rng.choice(self.atoms), rng.choice(self.atoms), 32, len(data) // 4) + data)
            elif rng.random() < 0.5:                                                    # ConvertSelection
                send(struct.pack("<BxH5I", 24, 6, self.own, *(rng.choice(self.atoms) for _ in range(3)), 0))
            else:                                                                       # SetSelectionOwner
                send(struct.pack("<BxH3I", 22, 4, self.own, rng.choice(self.atoms), 0))


class Session:
    def __init__(self, xvfb, wx11, out):
        self.dir = out
        rd, wr = os.pipe()
        self.xlog, self.log = out / f"xvfb-{os.getpid()}.log", out / f"wx11-{os.getpid()}.log"
        self.x = subprocess.Popen([xvfb, "-screen", "0", "800x600x24", "-noreset", "-nolisten", "tcp",
                                   "-displayfd", str(wr)], pass_fds=(wr,), stdout=subprocess.DEVNULL,
                                  stderr=open(self.xlog, "wb"))
        os.close(wr)
        with os.fdopen(rd) as f:
            self.display = int(f.readline())
        run = out / f"run-{os.getpid()}"
        run.mkdir(mode=0o700, exist_ok=True)
        self.path = run / "wl"
        self.path.unlink(missing_ok=True)
        env = {k: v for k, v in os.environ.items() if k not in ("XAUTHORITY", "WAYLAND_DISPLAY")}
        env.update(XDG_RUNTIME_DIR=str(run), DISPLAY=f":{self.display}", RUST_BACKTRACE="1")
        self.wl = subprocess.Popen([wx11, "--socket", "wl"], env=env, stdout=subprocess.DEVNULL,
                                   stderr=open(self.log, "wb"))
        end = time.monotonic() + 10
        while not self.path.exists():
            if time.monotonic() > end or self.wl.poll() is not None:
                raise RuntimeError("wx11 did not start: " + self.log.read_text())
            time.sleep(0.02)

    def problem(self):
        for name, proc in (("wx11", self.wl), ("Xvfb", self.x)):
            if proc.poll() is not None:
                return f"{name} ended ({proc.returncode})"
        if b"panicked" in self.log.read_bytes():
            return "panic"
        return None

    def rss(self):
        with open(f"/proc/{self.wl.pid}/statm") as f:
            return int(f.read().split()[1]) * os.sysconf("SC_PAGE_SIZE") // 1048576

    def stop(self):
        for proc in (self.wl, self.x):
            if proc.poll() is None:
                proc.send_signal(signal.SIGKILL if proc is self.wl else signal.SIGTERM)
            proc.wait()


def batch(session, schema, seed, requests):
    """one run of two clients; returns what went wrong, and how much was sent"""
    rng, sent, errors = random.Random(seed), 0, collections.Counter()
    x = XSide(session.display, rng)
    clients = []
    try:
        for _ in range(requests):
            while len(clients) < 2:
                c = Client(str(session.path), schema, rng)
                clients.append(c)
                try:
                    c.setup()
                except Gone:
                    clients.remove(c)
                    c.close()
            if rng.random() < 0.15:
                x.act()
            c = rng.choice(clients)
            try:
                c.random_request()
                sent += 1
                if rng.random() < 0.1:
                    c.sync()
                else:
                    c.read()
            except Gone:
                errors[c.error[:60] if c.error else b"closed"] += 1
                clients.remove(c)
                c.close()
            if session.wl.poll() is not None:
                break
        for c in clients:
            c.close()
        # it still answers somebody new
        c = Client(str(session.path), schema, rng)
        c.sync()
        c.close()
    except socket.timeout:
        where = traceback.format_exc()
        try:
            c = Client(str(session.path), schema, rng)
            c.sync()
            c.close()
            what = "one client waits"
        except (OSError, Gone):
            what = "hang"
        stat = Path(f"/proc/{session.wl.pid}/stat").read_text().rsplit(")", 1)[1].split()
        with open(session.log, "a") as f:
            f.write(f"{where}\n{what}: wx11 state {stat[0]}, ticks {stat[11]}+{stat[12]}\n")
        return what, sent, errors
    except (OSError, Gone):
        time.sleep(0.3)
        return session.problem() or "refuses connections", sent, errors
    finally:
        for c in clients:
            c.sock.close()
        x.conn.close()
        x.im.c.close()
    return session.problem(), sent, errors


def signature(session, what):
    """the panic's place, to tell problems apart"""
    for line in session.log.read_text(errors="replace").splitlines():
        if "panicked at" in line:
            return line.split("panicked at", 1)[1].strip()
    return what


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--xvfb", required=True)
    p.add_argument("--wx11", required=True, help="a debug build: checks overflows")
    p.add_argument("--wayland", required=True, help="wayland.xml")
    p.add_argument("--protocols", required=True, help="directory of wayland-protocols")
    p.add_argument("--out", required=True)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--seconds", type=float, default=60)
    p.add_argument("--requests", type=int, default=300, help="per batch")
    p.add_argument("--batch", help="repeat only this batch (SEED:N)")
    p.add_argument("--stats", action="store_true")
    a = p.parse_args()
    out = Path(a.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    xvfb, wx11 = os.path.abspath(a.xvfb), os.path.abspath(a.wx11)
    schema = Schema(a.wayland, a.protocols)
    found, total, n, errors = {}, 0, 0, collections.Counter()
    session, first, end = None, 0, time.monotonic() + a.seconds
    while time.monotonic() < end:
        n += 1
        seed = a.batch or f"{a.seed}:{n}"
        if session is None:
            session, first = Session(xvfb, wx11, out), None
        what, sent, e = batch(session, schema, seed, a.requests)
        total += sent
        errors += e
        if what is None and first is None:
            first = session.rss()
        elif what is None and session.rss() > first + 1500:
            what = "memory grows"
        if what:
            sig = signature(session, what)
            if sig not in found:
                found[sig] = seed
                (out / f"wl-find-{a.seed}-{len(found)}.txt").write_text(
                    f"{sig}\n--batch {seed} --requests {a.requests}\n\n"
                    + session.log.read_text(errors="replace")[-6000:])
                print(f"FOUND {what}: {sig} (batch {seed})", flush=True)
            session.stop()
            session = None
        if a.batch:
            break
    if session:
        session.stop()
    if a.stats:
        for k, v in errors.most_common(25):
            print(f"{v:6} {k.decode(errors='replace')}")
    print(f"[{a.seed}] {n} batches, {total} requests, {sum(errors.values())} connections ended, "
          f"{len(found)} different problems")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
