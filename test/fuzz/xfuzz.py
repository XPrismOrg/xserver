#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Protocol fuzzer for the X server.

Builds requests from xcb-proto's descriptions (plus X-NAMESPACE, below), with
ids of things that exist and lengths that fit, and damages some of them. Best
run against an Xvfb built with -Db_sanitize=address,undefined:

    xfuzz.py --server build/hw/vfb/Xvfb --proto /usr/share/xcb --out DIR \\
             [--seed N] [--seconds N] [--namespace]

Every server crash, sanitizer report or hang is written to DIR with the
requests that led to it. `--replay FILE [--minimize]` runs those again.
Only ever starts servers of its own, on free display numbers.
"""
import argparse
import os
import pickle
import random
import re
import select
import signal
import socket
import struct
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path

PROTO = b"MIT-MAGIC-COOKIE-1"
ROOT_COOKIE, BOX_COOKIE = b"\x11" * 16, b"\x22" * 16

BASE = {"CARD8": 1, "BYTE": 1, "BOOL": 1, "char": 1, "INT8": 1, "void": 1, "CARD16": 2,
        "INT16": 2, "CARD32": 4, "INT32": 4, "float": 4, "fd": 0, "CARD64": 8, "INT64": 8,
        "double": 8}
FMT = {1: "B", 2: "H", 4: "I", 8: "Q"}

# requests that only make the run useless or slow
SKIP = {("xproto", "GrabServer"), ("xproto", "SetCloseDownMode"), ("xproto", "SetFontPath"),
        ("xproto", "ChangeHosts"), ("xproto", "SetAccessControl"), ("xtest", "GrabControl")}

# ends a client, or puts it to sleep until something happens
RARE = {("xproto", "KillClient"), ("sync", "Await"), ("sync", "AwaitFence")}

XNS = """<xcb header="xnamespace" extension-xname="X-NAMESPACE">
 <request name="QueryVersion" opcode="0"><field type="CARD16" name="a"/><field type="CARD16" name="b"/></request>
 <request name="ListNamespaces" opcode="1"/>
 <request name="Create" opcode="2"><field type="CARD32" name="caps"/><field type="CARD32" name="attrs"/><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="Delete" opcode="3"><field type="CARD8" name="f"/><pad bytes="1"/><field type="CARD16" name="n"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="Query" opcode="4"><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="SetFlags" opcode="5"><field type="CARD32" name="mask"/><field type="CARD32" name="caps"/><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="AddAuthToken" opcode="6"><field type="CARD16" name="n"/><field type="CARD16" name="p"/><field type="CARD16" name="d"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/><list type="char" name="t"><fieldref>p</fieldref></list><pad align="4"/><list type="char" name="u"><fieldref>d</fieldref></list><pad align="4"/></request>
 <request name="RemoveAuthToken" opcode="7"><field type="CARD32" name="h"/><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="ListAuthTokens" opcode="8"><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="GetClientNamespace" opcode="9"><field type="WINDOW" name="r"/></request>
 <request name="AddListener" opcode="10"><field type="CARD16" name="n"/><field type="CARD16" name="p"/><field type="CARD16" name="i"/><field type="CARD16" name="e"/><field type="CARD32" name="c"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/><list type="char" name="t"><fieldref>p</fieldref></list><pad align="4"/><fd name="x"/><fd name="y"/></request>
 <request name="RemoveListener" opcode="11"><field type="CARD32" name="h"/></request>
 <request name="GetClientInfo" opcode="12"><field type="WINDOW" name="r"/></request>
 <request name="SetGrants" opcode="13"><field type="CARD32" name="g"/><field type="CARD16" name="n"/><pad bytes="2"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/></request>
 <request name="SetPermissionAgent" opcode="14"><field type="BOOL" name="e"/><pad bytes="3"/></request>
 <request name="AnswerPermission" opcode="15"><field type="CARD32" name="id"/><field type="CARD8" name="a"/><pad bytes="3"/></request>
 <request name="SetInjectScope" opcode="16"><field type="CARD16" name="n"/><field type="CARD16" name="t"/><list type="char" name="s"><fieldref>n</fieldref></list><pad align="4"/><list type="char" name="u"><fieldref>t</fieldref></list><pad align="4"/></request>
</xcb>"""


class Schema:
    def __init__(self, directory):
        self.xid, self.alias, self.union = set(), {}, {}
        self.struct, self.enum, self.requests, self.ext = {}, {}, [], {}
        roots = [ET.parse(p).getroot() for p in sorted(Path(directory).glob("*.xml"))]
        roots.append(ET.fromstring(XNS))
        for r in roots:
            header = r.get("header")
            if r.get("extension-xname"):
                self.ext[header] = r.get("extension-xname")
            for e in r:
                n = e.get("name")
                if e.tag == "xidtype":
                    self.xid.add(n)
                elif e.tag == "xidunion":
                    self.union[n] = [t.text for t in e]
                elif e.tag == "typedef":
                    self.alias[e.get("newname")] = e.get("oldname")
                elif e.tag in ("struct", "union"):
                    self.struct[n] = e
                elif e.tag == "enum":
                    v, items = 0, {}
                    for i in e.findall("item"):
                        if i.find("value") is not None:
                            v = int(i.find("value").text, 0)
                        elif i.find("bit") is not None:
                            v = 1 << int(i.find("bit").text)
                        items[i.get("name")] = v
                        v += 1
                    self.enum[n] = items
                elif e.tag == "request" and (header, n) not in SKIP:
                    self.requests.append((header, n, int(e.get("opcode")), e))


class Gen:
    """makes the requests of one batch"""

    def __init__(self, schema, rng):
        self.s, self.r = schema, rng
        self.pool = {}          # xid type -> ids
        self.atoms = list(range(1, 75))
        self.bo = "<"
        self.fds = 0
        self.fresh = None

    def number(self, size):
        r = self.r
        k = r.random()
        if k < 0.62:
            v = r.choice((0, 1, 1, 2, 3, 4, 5, 8, 10, 16, 24, 32, 50, 64, 100))
        elif k < 0.8:
            v = r.randrange(256)
        elif k < 0.93:
            top = 1 << (8 * size)
            v = r.choice((top - 1, top // 2, top // 2 - 1, top - 2, top // 4, 0xFFFF, 0x7FFF,
                          0x8000, 0x10000, 0xFFFFFFF0 // max(1, r.randrange(1, 13))))
        else:
            v = r.getrandbits(8 * size)
        return v & ((1 << (8 * size)) - 1)

    def xid_of(self, t):
        r = self.r
        if t in self.s.union:
            t = r.choice(self.s.union[t])
        if self.fresh:
            xid, self.fresh = self.fresh, None
            self.pool.setdefault(t, []).append(xid)
            return xid
        ids = self.pool.get(t)
        if ids and r.random() < 0.93:
            return r.choice(ids[-12:] if r.random() < 0.7 else ids)
        if r.random() < 0.5:
            return r.choice((0, 1))
        everything = [i for v in self.pool.values() for i in v]
        return r.choice(everything) if everything else 0

    def value(self, t, field=None):
        """bytes of one value of type @t"""
        t = t.split(":")[-1]
        if t == "ATOM":
            return struct.pack(self.bo + "I", self.r.choice(self.atoms))
        if t in self.s.xid or t in self.s.union:
            return struct.pack(self.bo + "I", self.xid_of(t))
        if t in BASE:
            size = BASE[t]
            if not size:
                self.fds += 1
                return b""
            enum = None
            if field is not None:
                enum = field.get("enum") or field.get("altenum") or field.get("mask")
            items = self.s.enum.get((enum or "").split(":")[-1])
            if items and self.r.random() < 0.9:
                v = self.r.choice(list(items.values()))
                if field.get("mask"):
                    for _ in range(self.r.randrange(3)):
                        v |= self.r.choice(list(items.values()))
                v &= (1 << (8 * size)) - 1
            else:
                v = self.number(size)
            return struct.pack(self.bo + FMT[size], v)
        if t in self.s.alias:
            return self.value(self.s.alias[t], field)
        if t in self.s.struct:
            e = self.s.struct[t]
            if e.tag == "union":
                kids = [k for k in e if k.tag in ("field", "list")]
                return b"".join(p[1] for p in self.fields([self.r.choice(kids)]))
            return b"".join(p[1] for p in self.fields(e))
        return struct.pack(self.bo + "I", self.number(4))

    def fields(self, elements, start=0):
        """[name, bytes] parts of a request or struct body"""
        out, at = [], start

        def add(name, data):
            nonlocal at
            out.append([name, data])
            at += len(data)

        def known(name):
            for p in out:
                if p[0] == name and len(p[1]) in FMT:
                    return p
            return None

        for e in elements:
            if e.tag == "pad":
                add(None, b"\0" * (int(e.get("bytes")) if e.get("bytes")
                                   else -at % int(e.get("align"))))
            elif e.tag == "field":
                add(e.get("name"), self.value(e.get("type"), e))
            elif e.tag == "fd":
                self.fds += 1
            elif e.tag == "exprfield":
                add(e.get("name"), self.value(e.get("type"), e))
            elif e.tag == "list":
                n = self.r.choice((0, 1, 1, 2, 3, 4, 8, self.r.randrange(40)))
                fixed = e.find("value")
                if fixed is not None and len(e) == 1:
                    n = int(fixed.text, 0)
                data = b"".join(self.value(e.get("type"), e) for _ in range(n))
                ref = e.find(".//fieldref")
                p = known(ref.text) if ref is not None else None
                if p and self.r.random() < 0.95:
                    count = n
                    op = e.find("op")           # e.g. a list of n * 2 items
                    mul = op.find("value") if op is not None else None
                    if op is not None and op.get("op") == "*" and mul is not None:
                        count = n // max(1, int(mul.text, 0))
                        data = data[:len(data) // max(n, 1) * count * int(mul.text, 0)]
                    size = len(p[1])
                    p[1] = struct.pack(self.bo + FMT[size], count & ((1 << 8 * size) - 1))
                add(e.get("name"), data)
            elif e.tag == "switch":
                ref = e.find("fieldref")
                p = known(ref.text) if ref is not None else None
                val = struct.unpack(self.bo + FMT[len(p[1])], p[1])[0] if p else 0
                for case in e:
                    if case.tag not in ("bitcase", "case"):
                        continue
                    refs = [self.s.enum.get(x.get("ref").split(":")[-1], {}).get(x.text, 0)
                            for x in case.findall("enumref")]
                    if any(val & x if case.tag == "bitcase" else val == x for x in refs):
                        for q in self.fields([k for k in case if k.tag != "enumref"], at):
                            add(*q)
        return out

    def request(self, major, header, name, opcode, e, alloc):
        self.fds = 0
        self.fresh = None
        if re.match(r"(Create|Open|Alloc|Name|AddGlyphSet|AttachFd|Attach$|Reference)", name) and \
                self.r.random() < 0.93:
            self.fresh = alloc()
        body = [k for k in e if k.tag not in ("reply", "doc")]
        if header == "xproto":
            first = body[:1]
            if first and first[0].tag in ("field", "pad") and \
                    (first[0].get("bytes") == "1" or BASE.get(self.resolve(first[0])) == 1):
                head = b"".join(p[1] for p in self.fields(first))
                rest = self.fields(body[1:], 4)
                # a list's length may be that first byte
                data = bytes([major]) + head + b"\0\0" + b"".join(p[1] for p in rest)
            else:
                data = bytes([major, 0, 0, 0]) + b"".join(p[1] for p in self.fields(body, 4))
        else:
            data = bytes([major, opcode, 0, 0]) + b"".join(p[1] for p in self.fields(body, 4))
        data += b"\0" * (-len(data) % 4)
        r = self.r
        if r.random() < 0.06 and len(data) > 4:        # damage it
            d = bytearray(data)
            for _ in range(r.randrange(1, 4)):
                i = r.randrange(4, len(d))
                d[i] = r.choice((0, 1, 0x7F, 0x80, 0xFF, r.randrange(256)))
            if r.random() < 0.4:                        # cut, or with more behind
                d = d[:4 * r.randrange(1, len(d) // 4 + 1)]
            elif r.random() < 0.3:
                d += os.urandom(0) + r.randbytes(4 * r.randrange(1, 20))
            data = bytes(d)
        data = data[:4 * 0xFFFF]
        return data[:2] + struct.pack(self.bo + "H", len(data) // 4) + data[4:], self.fds

    def resolve(self, field):
        t = (field.get("type") or "").split(":")[-1]
        while t in self.s.alias:
            t = self.s.alias[t]
        return t


class Dead(Exception):
    pass


class Client:
    def __init__(self, path, swapped, cookie):
        self.bo = ">" if swapped else "<"
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(5)
        self.ok = self.errors = 0
        self.kinds = {}
        self.seq = 0
        self.sent = {}
        self.buf = b""
        try:
            self.sock.connect(path)
            name, data = (PROTO, cookie) if cookie else (b"", b"")
            self.sock.sendall(struct.pack(self.bo + "BxHHHHxx", 0x42 if swapped else 0x6C, 11, 0,
                                          len(name), len(data)) +
                              name + b"\0" * (-len(name) % 4) + data)
            head = self.exact(8)
            body = self.exact(4 * struct.unpack_from(self.bo + "H", head, 6)[0])
        except OSError as e:
            raise Dead(f"connect: {e}") from e
        if head[0] != 1:
            raise Dead("refused")
        self.base = struct.unpack_from(self.bo + "I", body, 4)[0]
        vendor, formats = struct.unpack_from(self.bo + "H", body, 16)[0], body[21]
        at = 32 + (vendor + 3 & ~3) + 8 * formats
        self.root, self.cmap = struct.unpack_from(self.bo + "II", body, at)
        self.visual = struct.unpack_from(self.bo + "I", body, at + 32)[0]
        self.next = 0

    def exact(self, n):
        b = b""
        while len(b) < n:
            c = self.sock.recv(n - len(b))
            if not c:
                raise Dead("closed")
            b += c
        return b

    def alloc(self):
        self.next += 1
        return self.base | self.next

    def send(self, data, fds=0, what=None):
        self.drain()
        self.seq = (self.seq + 1) & 0xFFFF
        self.sent[self.seq] = what
        handles = []
        try:
            for _ in range(min(fds, 4)):
                fd = os.memfd_create("xfuzz")
                os.ftruncate(fd, 65536)
                handles.append(fd)
            if handles:
                socket.send_fds(self.sock, [data], handles)
            else:
                self.sock.sendall(data)
        except OSError as e:
            raise Dead(f"send: {e}") from e
        finally:
            for h in handles:
                os.close(h)

    def drain(self):
        """read what came; events and replies are only counted"""
        while select.select([self.sock], [], [], 0)[0]:
            try:
                c = self.sock.recv(1 << 16)
            except OSError as e:
                raise Dead(str(e)) from e
            if not c:
                raise Dead("closed")
            self.buf += c
            while len(self.buf) >= 32:
                n, kind = 32, self.buf[0] & 0x7F
                if kind in (1, 35):
                    n += 4 * struct.unpack_from(self.bo + "I", self.buf, 4)[0]
                if len(self.buf) < n:
                    break
                if kind == 0:
                    self.errors += 1
                    w = self.sent.get(struct.unpack_from(self.bo + "H", self.buf, 2)[0])
                    self.kinds[w] = self.kinds.get(w, 0) + 1
                self.buf = self.buf[n:]

    def sync(self, timeout=20):
        self.drain()
        self.seq = (self.seq + 1) & 0xFFFF
        want = self.seq
        try:
            self.sock.sendall(struct.pack(self.bo + "BxH", 43, 1))
            end = time.monotonic() + timeout
            while time.monotonic() < end:
                while len(self.buf) >= 32:
                    n, kind = 32, self.buf[0] & 0x7F
                    if kind in (1, 35):
                        n += 4 * struct.unpack_from(self.bo + "I", self.buf, 4)[0]
                    if len(self.buf) < n:
                        break
                    seq = struct.unpack_from(self.bo + "H", self.buf, 2)[0]
                    if kind == 0:
                        self.errors += 1
                        w = self.sent.get(seq)
                        self.kinds[w] = self.kinds.get(w, 0) + 1
                    self.buf = self.buf[n:]
                    if kind == 1 and seq == want:
                        return True
                if select.select([self.sock], [], [], 0.5)[0]:
                    c = self.sock.recv(1 << 16)
                    if not c:
                        raise Dead("closed")
                    self.buf += c
        except OSError as e:
            raise Dead(str(e)) from e
        return False

    def ask(self, data, what=None):
        """send a request of which nothing else is pending; its reply, or None"""
        self.sync()
        self.seq = (self.seq + 1) & 0xFFFF
        self.sent[self.seq] = what
        try:
            self.sock.sendall(data)
            while True:
                r = self.exact(32)
                if r[0] == 1:
                    return r + self.exact(4 * struct.unpack_from(self.bo + "I", r, 4)[0])
                if r[0] == 0:
                    return None
                if r[0] & 0x7F == 35:
                    self.exact(4 * struct.unpack_from(self.bo + "I", r, 4)[0])
        except OSError as e:
            raise Dead(str(e)) from e

    def extension(self, name):
        self.sync()
        n = name.encode()
        self.seq = (self.seq + 1) & 0xFFFF
        self.sock.sendall(struct.pack(self.bo + "BxHHxx", 98, 2 + (len(n) + 3) // 4, len(n)) +
                          n + b"\0" * (-len(n) % 4))
        while True:
            while len(self.buf) < 32:
                self.buf += self.exact(32 - len(self.buf))
            r, self.buf = self.buf[:32], self.buf[32:]
            if r[0] == 1:
                return r[9] if r[8] else None

    def close(self):
        self.sock.close()


class Server:
    def __init__(self, binary, workdir, namespace, leaks=False):
        self.dir = Path(workdir)
        self.dir.mkdir(parents=True, exist_ok=True)
        self.log = self.dir / f"server-{os.getpid()}.log"
        args = [binary, "-screen", "0", "640x480x24", "-noreset", "+byteswappedclients",
                "-nolisten", "tcp"]
        self.namespace = namespace
        if namespace:
            conf = self.dir / f"ns-{os.getpid()}.conf"
            conf.write_text(f"auth {PROTO.decode()} {ROOT_COOKIE.hex()}\n"
                            f"namespace box root\n  auth {PROTO.decode()} {BOX_COOKIE.hex()}\n"
                            f"  allow xinput shape xkeyboard\n  grant window.inspect input.inject\n")
            args += ["-namespace", str(conf), "-capmode", "enforce"]
        rd, wr = os.pipe()
        env = {k: v for k, v in os.environ.items() if k not in ("DISPLAY", "WAYLAND_DISPLAY")}
        self.leaks = leaks
        env["ASAN_OPTIONS"] = (f"detect_leaks={int(leaks)}:abort_on_error=0:allocator_may_return_null=1:"
                               "max_allocation_size_mb=1024:hard_rss_limit_mb=6000:"
                               "handle_abort=2:handle_segv=2:handle_sigfpe=2:handle_sigbus=2")
        env["UBSAN_OPTIONS"] = "print_stacktrace=1"
        self.proc = subprocess.Popen(args + ["-displayfd", str(wr)], pass_fds=(wr,), env=env,
                                     stdout=subprocess.DEVNULL, stderr=open(self.log, "wb"),
                                     cwd=self.dir)
        os.close(wr)
        num = b""
        while not num.endswith(b"\n"):
            c = os.read(rd, 16)
            if not c:
                raise RuntimeError("server did not start: " + self.log.read_text()[-2000:])
            num += c
        os.close(rd)
        self.path = f"/tmp/.X11-unix/X{int(num)}"

    def text(self):
        return self.log.read_text(errors="replace")

    def problem(self):
        """a sanitizer report or crash so far: (signature, text), or None"""
        t = self.text()
        m = re.search(r"^.*(runtime error|ERROR: AddressSanitizer|Assertion|Fatal server error|"
                      r"Caught signal|\bBUG: triggered).*$", t, re.M)
        if not m and self.proc.poll() is None:
            return None
        if not m:
            return f"exit {self.proc.returncode}", t[-3000:]
        text = t[m.start():]
        line = re.sub(r"^.*/(?=[^/]+\.[ch]:)", "", m.group(0))
        where = re.match(r"[^/ ]+\.[ch]:\d+", line)     # keep the line number
        rest = re.sub(r"0x[0-9a-f]+|-?\d+", "#", line[where.end() if where else 0:])
        line = (where.group(0) if where else "") + rest
        frames = [f for f in re.findall(r"#\d+ \S+ in (\S+)", text)
                  if not f.startswith(("__", "mem", "str", "_"))][:3]
        return line[:150] + " | " + " < ".join(frames), text[:6000]

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(600 if self.leaks else 10)      # looking for leaks takes time
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()


def add_leaks(server, total):
    """adds what LeakSanitizer says to total: {backtrace: [objects, bytes, servers]}"""
    for m in re.finditer(r"^(?:Direct|Indirect) leak of (\d+) byte\(s\) in (\d+) object\(s\).*\n"
                         r"((?: +#.*\n)+)", server.text(), re.M):
        frames = re.findall(r"in (\S+) \S*?([^/ ]+\.[ch]:\d+)", m.group(3))
        kind = m.group(0).split()[0]
        key = kind + ": " + " < ".join(f"{f} {at}" for f, at in frames[:9])
        t = total.setdefault(key, [0, 0, 0])
        t[0] += int(m.group(2))
        t[1] += int(m.group(1))
        t[2] += 1


def cookie(server, i):
    if not server.namespace:
        return None
    return ROOT_COOKIE if i == 0 else BOX_COOKIE


def furnish(c, i, ids, send, ops, rng):
    """things that random requests would hardly ever get right"""
    o, bo = c.opcodes, c.bo

    def req(h, minor, fmt, *args, data=b"", fds=0):
        d = struct.pack(bo + fmt, *args) + data
        d += b"\0" * (-len(d) % 4)
        send(i, struct.pack(bo + "BBH", o[h], minor, 1 + len(d) // 4) + d, fds, (h, "setup"))

    def ask(h, minor, fmt, *args):
        d = struct.pack(bo + fmt, *args)
        d = struct.pack(bo + "BBH", o[h], minor, 1 + len(d) // 4) + d
        ops.append(("req", i, d, 0))
        return c.ask(d, (h, "setup"))

    def new(kind):
        xid = c.alloc()
        ids.setdefault(kind, []).append(xid)
        return xid

    windows, pixmaps = ids["WINDOW"][-2:], ids["PIXMAP"][-2:]
    font, cursor_font = new("FONT"), new("FONT")
    for f, name in ((font, b"fixed"), (cursor_font, b"cursor")):
        send(i, struct.pack(bo + "BxHIHxx", 45, 3 + (len(name) + 3) // 4, f, len(name)) + name +
             b"\0" * (-len(name) % 4), 0, ("xproto", "setup"))
    send(i, struct.pack(bo + "BxHIIIHH6H", 94, 8, new("CURSOR"), cursor_font, cursor_font, 34, 35,
                        0, 0, 0, 65535, 65535, 65535), 0, ("xproto", "setup"))
    bitmap = new("PIXMAP")
    send(i, struct.pack(bo + "BBHIIHH", 53, 1, 4, bitmap, c.root, 16, 16), 0, ("xproto", "setup"))

    if o.get("render"):
        r = ask("render", 1, "")
        formats = []
        if r:
            for n in range(struct.unpack_from(bo + "I", r, 8)[0]):
                f, _, depth = struct.unpack_from(bo + "IBB", r, 32 + 28 * n)
                formats.append((depth, f))
                ids.setdefault("PICTFORMAT", []).append(f)
        for depth, drawables in ((24, windows + pixmaps), (1, [bitmap])):
            of = [f for d, f in formats if d == depth]
            for d in drawables:
                if of:
                    req("render", 4, "IIII", new("PICTURE"), d, rng.choice(of), 0)
        req("render", 33, "IHHHH", new("PICTURE"), 0xFFFF, 0, 0x8000, 0xFFFF)
        alpha = [f for d, f in formats if d == 8]
        if alpha:
            g = new("GLYPHSET")
            req("render", 17, "II", g, alpha[0])
            req("render", 20, "IIIIHHhhhh", g, 2, 1, 2, 8, 4, 0, 0, 8, 0,
                data=struct.pack(bo + "HHhhhh", 4, 4, 1, 2, 5, 0) + b"\x80" * 48)
    if o.get("xfixes"):
        req("xfixes", 5, "IhhHHhhHH", new("REGION"), 0, 0, 30, 30, 20, 20, 500, 3)
        if rng.random() < 0.3:
            req("xfixes", 31, "IIHHHHIHH", new("BARRIER"), c.root, 50, 0, 50, 300, 0, 0, 0)
    if o.get("sync"):
        req("sync", 2, "IiI", new("COUNTER"), 0, 5)
        req("sync", 14, "IIBxxx", windows[0], new("FENCE"), 0)
    if o.get("shm"):
        req("shm", 6, "IBxxx", new("SEG"), 0, fds=1)
    if o.get("damage"):
        req("damage", 1, "IIBxxx", new("DAMAGE"), windows[0], rng.randrange(4))
    if o.get("dbe"):
        req("dbe", 1, "IIBxxx", windows[0], new("BACK_BUFFER"), 0)
    if o.get("randr"):
        r = ask("randr", 8, "I", c.root)
        if r:
            crtcs, outputs, modes = struct.unpack_from(bo + "HHH", r, 16)
            at = 32
            for kind, n in (("CRTC", crtcs), ("OUTPUT", outputs)):
                ids.setdefault(kind, []).extend(struct.unpack_from(f"{bo}{n}I", r, at))
                at += 4 * n
            ids.setdefault("MODE", []).extend(
                struct.unpack_from(bo + "I", r, at + 32 * n)[0] for n in range(modes))
    if o.get("record"):
        req("record", 1, "IIIII4B2B2H2B2H8B", new("CONTEXT"), 0, 1, 1, 3,    # all clients
            0, 127, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 34, 2, 6, 0, 0, 0, 0)
    if o.get("glx") and rng.random() < 0.3:
        x = new("CONTEXT")
        req("glx", 3, "IIIIBxxx", x, c.visual, 0, 0, 0)
        ask("glx", 5, "III", windows[0], x, 0)


def batch(server, schema, rng, ops, stats, count):
    """one round of a few clients; ops records ("open", i, swapped), ("req", i, data, fds),
    ("close", i)"""
    clients, gens = {}, {}
    try:
        for i in range(rng.choice((1, 2, 3))):
            swapped = rng.random() < 0.25
            ops.append(("open", i, swapped))
            c = clients[i] = Client(server.path, swapped, cookie(server, i))
            c.opcodes = {h: c.extension(x) for h, x in schema.ext.items()}
            c.opcodes["xproto"] = 0
            g = gens[i] = Gen(schema, rng)
            g.bo = c.bo
        ids = {}
        for c in clients.values():
            ids.setdefault("WINDOW", []).append(c.root)
            ids.setdefault("COLORMAP", []).append(c.cmap)
            ids.setdefault("VISUALID", []).append(c.visual)
        for g in gens.values():
            g.pool = ids            # shared: clients use each other's things
        focus = rng.sample(sorted(schema.ext) + ["xproto"], 3) if rng.random() < 0.7 else None

        def send(i, data, fds, what):
            ops.append(("req", i, data, fds))
            stats[what] = stats.get(what, 0) + 1
            clients[i].send(data, fds, what)

        # versions first: several extensions refuse everything before
        for i, c in clients.items():
            for h, name, op, e in schema.requests:
                if c.opcodes.get(h) and name in ("QueryVersion", "UseExtension", "Initialize",
                                                 "XIQueryVersion", "GetExtensionVersion"):
                    body = {"xinput": (2, 4), "xkb": (1, 0)}.get(h, (9, 9))
                    if h == "xinput" and name != "XIQueryVersion":
                        continue
                    if h in ("randr", "render", "composite", "damage", "xfixes", "present", "dri3"):
                        f = "II"
                    elif h in ("sync", "screensaver", "xtest", "record", "shm", "xinput", "xkb", "res",
                               "xnamespace"):
                        f = "HH"
                    else:
                        continue
                    if h in ("sync", "screensaver", "res"):
                        f, body = "BBxx", (3, 1)
                    if h == "shm":
                        f, body = "", ()
                    if h == "xtest":
                        f, body = "BxH", (2, 2)
                    d = struct.pack(c.bo + f, *body)
                    send(i, struct.pack(c.bo + "BBH", c.opcodes[h], op, 1 + len(d) // 4) + d, 0,
                         (h, name))
            # something to work on
            for depth in (24, 24):
                w = c.alloc()
                ids["WINDOW"].append(w)
                send(i, struct.pack(c.bo + "BBHIIhhHHHHIII", 1, 0, 9, w, c.root,
                                    rng.randrange(-50, 200), rng.randrange(200), 100, 80, 1, 1, 0,
                                    1 << 11, 0x3FFFFF & rng.getrandbits(22)), 0, ("xproto", "setup"))
                send(i, struct.pack(c.bo + "BxHI", 8, 2, w), 0, ("xproto", "setup"))
                p, gc = c.alloc(), c.alloc()
                ids.setdefault("PIXMAP", []).append(p)
                ids.setdefault("GCONTEXT", []).append(gc)
                send(i, struct.pack(c.bo + "BBHIIHH", 53, depth, 4, p, w, 64, 48), 0,
                     ("xproto", "setup"))
                send(i, struct.pack(c.bo + "BxHIII", 55, 4, gc, w, 0), 0, ("xproto", "setup"))
            furnish(c, i, ids, send, ops, rng)
        for k in range(count):
            i = rng.choice(list(clients))
            c, g = clients[i], gens[i]
            while True:
                h, name, op, e = rng.choice(schema.requests)
                if focus and h not in focus and rng.random() < 0.8:
                    continue
                if h == "xproto" or c.opcodes.get(h):
                    break
            if (h, name) in RARE and rng.random() < 0.97:
                continue
            data, fds = g.request(op if h == "xproto" else c.opcodes[h], h, name, op, e, c.alloc)
            send(i, data, fds, (h, name))
            if k % 25 == 24 and server.problem():
                return
        for c in clients.values():
            c.drain()
    except Dead:
        pass        # a client may be refused or killed; the check below decides
    finally:
        for i, c in clients.items():
            for w, n in c.kinds.items():
                stats[("errors", w)] = stats.get(("errors", w), 0) + n
            ops.append(("close", i))
            c.close()


def settled(server):
    """the problem, once its report is complete: finding the symbols takes a while"""
    if re.search("AddressSanitizer|Assertion|Fatal", server.text()):
        try:
            server.proc.wait(60)
        except subprocess.TimeoutExpired:
            pass
    else:
        time.sleep(0.5)
    return server.problem()


def check(server):
    """after a batch: (signature, text) if something is wrong"""
    if server.problem():
        return settled(server)
    try:
        c = Client(server.path, False, cookie(server, 0))
        fine = c.sync()
        c.close()
    except Dead:
        fine = False
    time.sleep(0.02)
    if server.problem():
        return settled(server)
    if not fine:
        server.proc.send_signal(signal.SIGABRT)     # for a stack trace
        for _ in range(100):
            if server.proc.poll() is not None:
                break
            time.sleep(0.1)
        bad = server.problem()
        return ("hang " + bad[0].split("|")[-1], bad[1]) if bad else ("hang", "")
    return None


def replay(binary, workdir, namespace, ops):
    server = Server(binary, workdir, namespace)
    try:
        clients = {}
        for op in ops:
            try:
                if op[0] == "open":
                    clients[op[1]] = Client(server.path, op[2], cookie(server, op[1]))
                elif op[0] == "close":
                    if op[1] in clients:
                        c = clients.pop(op[1])
                        c.sync(5)
                        c.close()
                elif op[1] in clients:
                    clients[op[1]].send(op[2], op[3])
            except Dead:
                clients.pop(op[1], None)
        for c in clients.values():
            c.close()
        return check(server)
    except RuntimeError:
        return None
    finally:
        server.stop()


def minimize(binary, workdir, namespace, ops, signature):
    def bad(candidate):
        r = replay(binary, workdir, namespace, candidate)
        return r and r[0] == signature

    # whole batches from the front first
    starts = [i for i, o in enumerate(ops) if o[0] == "open" and (i == 0 or ops[i - 1][0] != "open")]
    for s in reversed(starts):
        if bad(ops[s:]):
            ops = ops[s:]
            break
    n = 2
    while True:
        reqs = [i for i, o in enumerate(ops) if o[0] == "req"]
        size = max(1, len(reqs) // n)
        for at in range(0, len(reqs), size):
            drop = set(reqs[at:at + size])
            candidate = [o for i, o in enumerate(ops) if i not in drop]
            if bad(candidate):
                ops = candidate
                break
        else:
            if size == 1:
                return ops
            n = min(len(reqs), n * 2)


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--server", required=True)
    p.add_argument("--proto", help="directory of xcb-proto's XML files")
    p.add_argument("--out", required=True)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--seconds", type=float, default=60)
    p.add_argument("--requests", type=int, default=400, help="per batch")
    p.add_argument("--namespace", action="store_true", help="confined clients, permissions on")
    p.add_argument("--stats", action="store_true")
    p.add_argument("--leaks", action="store_true", help="list what grows with the requests")
    p.add_argument("--replay")
    p.add_argument("--minimize", action="store_true")
    a = p.parse_args()
    a.server = os.path.abspath(a.server)         # it runs in a directory of its own
    out = Path(a.out)

    if a.replay:
        saved = pickle.loads(Path(a.replay).read_bytes())
        r = replay(a.server, out, saved["namespace"], saved["ops"])
        print(r[0] + "\n" + r[1] if r else "no problem")
        if r and a.minimize:
            ops = minimize(a.server, out, saved["namespace"], saved["ops"], r[0])
            for o in ops:
                print(o[0], o[1], o[2].hex(" ", 4) if o[0] == "req" else o[2:])
            Path(a.replay + ".min").write_bytes(pickle.dumps(dict(saved, ops=ops)))
        return 1 if r else 0

    schema = Schema(a.proto)
    rng = random.Random(a.seed)
    end = time.monotonic() + a.seconds
    stats, found, batches, leaks = {}, {}, 0, {}
    while time.monotonic() < end:
        server, ops = Server(a.server, out, a.namespace, a.leaks), []
        for _ in range(25):
            batch(server, schema, rng, ops, stats, a.requests)
            batches += 1
            bad = check(server)
            if bad:
                sig, text = bad
                if sig not in found:
                    name = out / f"find-{a.seed}-{len(found)}"
                    name.with_suffix(".txt").write_text(sig + "\n\n" + text)
                    name.with_suffix(".ops").write_bytes(
                        pickle.dumps({"namespace": a.namespace, "ops": ops}))
                    print(f"[{a.seed}] {name}: {sig}", flush=True)
                found[sig] = found.get(sig, 0) + 1
                break
            if time.monotonic() > end:
                break
        else:
            bad = None
        server.stop()
        if a.leaks and not bad:
            add_leaks(server, leaks)
    # what a server allocates once and never frees is not interesting
    for key, (objects, size, servers) in sorted(leaks.items(), key=lambda x: -x[1][0]):
        if objects > 2 * servers:
            print(f"LEAK {objects} objects, {size} bytes, {servers} servers: {key}")
    total = sum(v for k, v in stats.items() if k[0] != "errors")
    errors = sum(v for k, v in stats.items() if k[0] == "errors")
    print(f"[{a.seed}] {batches} batches, {total} requests, {errors} errors, "
          f"{len(found)} different problems", flush=True)
    if a.stats:
        for k in sorted(k for k in stats if k[0] != "errors"):
            print(f"  {k[0]}.{k[1]}: {stats[k]} sent, {stats.get(('errors', k), 0)} errors")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
