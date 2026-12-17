# SPDX-License-Identifier: MIT
"""Confined Xnamespace clients must not read other namespaces' pixels, nor
learn about their resources, and a seat without a pointer must not crash
the server.
"""
import struct
import pytest
from proto import render
from xclient import Extension, RawX11Connection, X11Error, X11Reply

P = b"MIT-MAGIC-COOKIE-1"
ROOT = bytes.fromhex("11" * 16)
SBOX = bytes.fromhex("22" * 16)
SECRET = 0x00C0FFEE

@pytest.fixture
def xserver_args(tmp_path):
    conf = tmp_path / "ns.conf"
    conf.write_text(f"auth {P.decode()} {ROOT.hex()}\nnamespace sandbox\n  auth {P.decode()} {SBOX.hex()}\n  allow shape\n")
    return ["-namespace", str(conf)]

def connect(x, c):
    return RawX11Connection(x.display_num, auth=(P, c))

def sync(conn):
    seq = conn.send_request(struct.pack("<BxH", 43, 1)); out = []
    while True:
        r = conn.recv_response(timeout=5.0)
        assert r is not None
        if not isinstance(r, X11Error) and r.response_type == 1 and r.sequence == seq:
            return out
        out.append(r)

def errs(rs): return [r for r in rs if isinstance(r, X11Error)]

def window(conn, x, y, w, h, bg):
    wid = conn.alloc_id()
    # override-redirect, background pixel
    conn.send_request(struct.pack("<BBHIIhhHHHHIIII", 1, 0, 10, wid, conn.root_window, x, y, w, h, 0, 1, 0,
                                  (1 << 1) | (1 << 9), bg, 1))
    conn.send_request(struct.pack("<BxHI", 8, 2, wid))
    return wid

def get_image(conn, d, x, y, w, h):
    conn.send_request(struct.pack("<BBHIhhHHI", 73, 2, 5, d, x, y, w, h, 0xFFFFFFFF))
    return sync(conn)

def pixels(rs):
    r = [r for r in rs if isinstance(r, X11Reply) and len(r.data) > 32]
    if not r: return None
    d = r[0].data[32:]
    return [p & 0xFFFFFF for p in struct.unpack(f"<{len(d)//4}I", d[:len(d)//4*4])]

def steal_with_render(conn, win, x, y, n):
    ext = conn.query_extension(Extension.RENDER); op = ext.opcode
    conn.send_request(render.QueryVersionRequest(opcode=op)); conn.recv_response(timeout=5.0)
    conn.send_request(render.QueryPictFormatsRequest(opcode=op))
    reply = render.QueryPictFormatsReply.from_reply(conn.recv_response(timeout=5.0).data, "<")
    fmt = next(f for f in reply.formats if f.depth == 24 and f.red == 16 and f.type == 1)
    pm = conn.alloc_id()
    conn.send_request(struct.pack("<BBHIIHH", 53, 24, 4, pm, conn.root_window, n, n))
    ps, pd = conn.alloc_id(), conn.alloc_id()
    for p, d in ((ps, win), (pd, pm)):
        conn.send_request(struct.pack("<BBHIIII", op, 4, 5, p, d, fmt.id, 0))
    conn.send_request(struct.pack("<BBHBxxxIIIhhhhhhHH", op, 8, 9, 1, ps, 0, pd, x, y, 0, 0, 0, 0, n, n))
    e = errs(sync(conn))
    return e, pixels(get_image(conn, pm, 0, 0, n, n))

def test_render_reads_other_windows(xserver):
    victim = connect(xserver, ROOT)
    window(victim, 200, 200, 64, 64, SECRET); assert not errs(sync(victim))
    spy = connect(xserver, SBOX)
    own = window(spy, 0, 0, 16, 16, 0x123456); assert not errs(sync(spy))
    # controls: the documented ways are refused
    r1 = get_image(spy, spy.root_window, 200, 200, 8, 8)
    r2 = get_image(spy, own, 200, 200, 8, 8)
    print("GetImage root:", r1); print("GetImage outside own window:", r2)
    assert errs(r1) and errs(r2)
    e, px = steal_with_render(spy, own, 200, 200, 8)
    print("RENDER errors:", e, "pixels:", [hex(p) for p in (px or [])[:4]])
    assert px is None or SECRET not in px, "confined client read another namespace's window"

def test_render_reads_unmapped(xserver):
    victim = connect(xserver, ROOT)
    window(victim, 200, 200, 64, 64, SECRET); sync(victim)
    spy = connect(xserver, SBOX)
    wid = spy.alloc_id()
    spy.send_request(struct.pack("<BBHIIhhHHHHIII", 1, 0, 9, wid, spy.root_window, 0, 0, 16, 16, 0, 1, 0, 1 << 1, 0))
    e, px = steal_with_render(spy, wid, 200, 200, 8)
    print(e, [hex(p) for p in (px or [])[:4]])
    assert px is None or SECRET not in px, "read without ever mapping a window"

def test_copyarea_control(xserver):
    victim = connect(xserver, ROOT)
    window(victim, 200, 200, 64, 64, SECRET); sync(victim)
    spy = connect(xserver, SBOX)
    own = window(spy, 0, 0, 16, 16, 0x123456)
    pm, gc = spy.alloc_id(), spy.alloc_id()
    spy.send_request(struct.pack("<BBHIIHH", 53, 24, 4, pm, spy.root_window, 8, 8))
    spy.send_request(struct.pack("<BxHIII", 55, 4, gc, pm, 0))
    spy.send_request(struct.pack("<BxHIIIhhhhHH", 62, 7, own, pm, gc, 200, 200, 0, 0, 8, 8))
    px = pixels(get_image(spy, pm, 0, 0, 8, 8))
    assert px and SECRET not in px

@pytest.mark.parametrize("mapped_first", [False, True])
@pytest.mark.parametrize("background", ["none", "pixel"])
@pytest.mark.parametrize("shaped", [False, True])
def test_composite_reads_below_own_window(xserver, shaped, background, mapped_first):
    """shaped=False is the control. SHAPE needs "allow shape" in the config."""
    victim = connect(xserver, ROOT)
    window(victim, 200, 200, 64, 64, SECRET); sync(victim)
    spy = connect(xserver, SBOX)
    op = spy.query_extension("Composite").opcode
    spy.send_request(struct.pack("<BBHII", op, 0, 3, 0, 4)); sync(spy)
    w = spy.alloc_id()      # right above the victim
    if background == "none":
        attrs = struct.pack("<II", 1 << 9, 1)
    else:
        attrs = struct.pack("<III", (1 << 1) | (1 << 9), 0x123456, 1)
    spy.send_request(struct.pack("<BBHIIhhHHHHI", 1, 0, 7 + len(attrs) // 4, w, spy.root_window,
                                 200, 200, 32, 32, 0, 1, 0) + attrs)
    if shaped:              # bounding shape: one pixel
        shape = spy.query_extension("SHAPE")
        assert shape, "SHAPE is not available to this client"
        spy.send_request(struct.pack("<BBHBBBxIhhhhHH", shape.opcode, 1, 6, 0, 0, 0, w,
                                     0, 0, 0, 0, 1, 1))
    if mapped_first:
        spy.send_request(struct.pack("<BxHI", 8, 2, w))
    spy.send_request(struct.pack("<BBHIBxxx", op, 1, 3, w, 1))      # RedirectWindow
    if not mapped_first:
        spy.send_request(struct.pack("<BxHI", 8, 2, w))
    pm = spy.alloc_id()
    spy.send_request(struct.pack("<BBHII", op, 6, 3, w, pm))        # NameWindowPixmap
    assert not errs(sync(spy))
    px = pixels(get_image(spy, pm, 0, 0, 32, 32))
    print({hex(p) for p in (px or [])})
    assert px is not None and SECRET not in px, "confined client read what is below its window"


RED, GREEN = 0xFF0000, 0x00FF00


def render_setup(conn):
    op = conn.query_extension(Extension.RENDER).opcode
    conn.send_request(render.QueryVersionRequest(opcode=op))
    conn.recv_response(timeout=5.0)
    conn.send_request(render.QueryPictFormatsRequest(opcode=op))
    reply = render.QueryPictFormatsReply.from_reply(conn.recv_response(timeout=5.0).data, "<")
    fmts = {(f.depth, f.red, f.alpha_mask): f.id for f in reply.formats if f.type == 1}
    return op, fmts[(24, 16, 0)]


def picture(conn, op, drawable, fmt, mask=0, values=()):
    pid = conn.alloc_id()
    conn.send_request(struct.pack(f"<BBHIIII{len(values)}I", op, 4, 5 + len(values),
                                  pid, drawable, fmt, mask, *values))
    return pid


def target(conn, op, fmt, n):
    pm = conn.alloc_id()
    conn.send_request(struct.pack("<BBHIIHH", 53, 24, 4, pm, conn.root_window, n, n))
    return pm, picture(conn, op, pm, fmt)


def composite(conn, op, src, mask, dst, sx, sy, n, mx=0, my=0):
    conn.send_request(struct.pack("<BBHBxxxIIIhhhhhhHH", op, 8, 9, 1, src, mask, dst,
                                  sx, sy, mx, my, 0, 0, n, n))


def spy_over(xserver, x=0, y=0, w=16, h=16):
    """the victim's window at 200,200, and one of the confined client"""
    victim = connect(xserver, ROOT)
    window(victim, 200, 200, 64, 64, SECRET)
    sync(victim)
    spy = connect(xserver, SBOX)
    own = window(spy, x, y, w, h, GREEN)
    assert not errs(sync(spy))
    return victim, spy, own


@pytest.mark.parametrize("how", ["transform", "repeat", "covered"])
def test_render_source_stays_in_window(xserver, how):
    if how == "covered":        # the victim's window is in front
        victim, spy, own = spy_over(xserver, 190, 190, 100, 100)
        victim.send_request(struct.pack("<BxHI", 8, 2, window(victim, 200, 200, 64, 64, SECRET)))
        sync(victim)
    else:
        victim, spy, own = spy_over(xserver)
    op, fmt = render_setup(spy)
    src = picture(spy, op, own, fmt, *((1, (1,)) if how == "repeat" else ()))
    pm, dst = target(spy, op, fmt, 8)
    sx = 10 if how == "covered" else 200
    if how == "transform":      # moves 0,0 to 200,200
        one, t = 1 << 16, 200 << 16
        spy.send_request(struct.pack("<BBHI9i", op, 28, 11, src, one, 0, t, 0, one, t, 0, 0, one))
        sx = 0
    composite(spy, op, src, 0, dst, sx, sx, 8)
    px = pixels(get_image(spy, pm, 0, 0, 8, 8))
    assert px and SECRET not in px
    if how == "repeat":         # the window's own contents, repeated
        assert set(px) == {GREEN}


@pytest.mark.parametrize("op_name", ["trapezoids", "triangles", "tristrip", "trifan"])
def test_render_shapes_stay_in_window(xserver, op_name):
    _, spy, own = spy_over(xserver)
    op, fmt = render_setup(spy)
    src = picture(spy, op, own, fmt)
    pm, dst = target(spy, op, fmt, 8)
    f = lambda v: v << 16
    if op_name == "trapezoids":
        minor, body = 10, struct.pack("<10i", 0, f(8), 0, 0, 0, f(8), f(8), 0, f(8), f(8))
    else:
        minor = {"triangles": 11, "tristrip": 12, "trifan": 13}[op_name]
        body = struct.pack("<6i", 0, 0, f(16), 0, 0, f(16))
    spy.send_request(struct.pack("<BBHBxxxIIIhh", op, minor, 6 + len(body) // 4, 1,
                                 src, dst, 0, 200, 200) + body)
    assert not errs(sync(spy))
    px = pixels(get_image(spy, pm, 0, 0, 8, 8))
    assert px and SECRET not in px


def test_render_source_still_works(xserver):
    """inside the window, with its own child, for the confined client"""
    _, spy, own = spy_over(xserver)
    child = spy.alloc_id()
    spy.send_request(struct.pack("<BBHIIhhHHHHIII", 1, 0, 9, child, own, 8, 8, 8, 8, 0, 1, 0, 2, RED))
    spy.send_request(struct.pack("<BxHI", 8, 2, child))
    op, fmt = render_setup(spy)
    src = picture(spy, op, own, fmt)
    for at, n, want in ((0, 4, {GREEN}), (8, 4, {RED}), (4, 8, {RED, GREEN}), (12, 8, {RED, 0})):
        pm, dst = target(spy, op, fmt, n)
        composite(spy, op, src, 0, dst, at, at, n)
        assert set(pixels(get_image(spy, pm, 0, 0, n, n))) == want, at


def test_render_unconfined_source(xserver):
    """control: the root namespace may read the screen this way"""
    victim, _, _ = spy_over(xserver)
    own = window(victim, 0, 100, 16, 16, GREEN)
    e, px = steal_with_render(victim, own, 200, 100, 8)
    assert not e and SECRET in px


def test_render_cursor_from_window(xserver):
    """a cursor made from a covered window holds the window's pixels only"""
    victim, spy, own = spy_over(xserver, 200, 200, 16, 16)
    window(victim, 200, 200, 64, 64, SECRET)
    sync(victim)
    op, fmt = render_setup(spy)
    src = picture(spy, op, own, fmt)
    cur = spy.alloc_id()
    spy.send_request(struct.pack("<BBHIIHH", op, 27, 4, cur, src, 0, 0))
    spy.send_request(struct.pack("<BxHII", 2, 4, own, 1 << 14) + struct.pack("<I", cur))
    assert not errs(sync(spy))
    # under the pointer, so that the victim can look at the cursor
    victim.send_request(struct.pack("<BxHIIHHHHhh", 41, 6, 0, victim.root_window, 0, 0, 0, 0, 205, 205))
    for w in [own]:
        spy.send_request(struct.pack("<BxHIHxxI", 12, 4, w, 1 << 6, 0))     # raise
    sync(spy)
    fx = victim.query_extension("XFIXES").opcode
    victim.send_request(struct.pack("<BBHII", fx, 0, 3, 4, 0))
    sync(victim)
    victim.send_request(struct.pack("<BBH", fx, 4, 1))
    r = [r for r in sync(victim) if isinstance(r, X11Reply)][0]
    w, h = struct.unpack_from("<HH", r.data, 12)
    argb = struct.unpack_from(f"<{w * h}I", r.data, 32)
    assert (w, h) == (16, 16)
    assert SECRET not in {p & 0xFFFFFF for p in argb}


def test_xres_resource_bytes(xserver):
    victim, spy, _ = spy_over(xserver)
    op = spy.query_extension("X-Resource").opcode
    spy.send_request(struct.pack("<BBHBBxx", op, 0, 2, 1, 2))
    sync(spy)
    base = victim.alloc_id() & ~0x1FFFFF
    # all resources of the victim, then those of all clients
    for client in (base, 0):
        spy.send_request(struct.pack("<BBHIIII", op, 5, 5, client, 1, 0, 0))
        for r in sync(spy):
            if isinstance(r, X11Error):
                continue
            body = r.data[32:]
            ids = struct.unpack(f"<{len(body) // 4}I", body[:len(body) // 4 * 4])
            assert not [i for i in ids if i & ~0x1FFFFF == base]


@pytest.mark.parametrize("enable", [0, 1])
def test_focus_of_a_seat_without_pointer(xserver, enable):
    c = connect(xserver, ROOT)
    op = c.query_extension("XInputExtension").opcode
    c.send_request(struct.pack("<BBHHH", op, 47, 2, 2, 3))
    c.send_request(struct.pack("<BBHBxxxHHHBB", op, 43, 5, 1, 1, 3, 4, 1, enable) + b"seat")
    assert not errs(sync(c))
    # every focus change: pointer root, none, window, and back
    c.send_request(struct.pack("<BBHHxx", op, 48, 2, 0))
    r = [r for r in sync(c) if isinstance(r, X11Reply)][0]
    n, off, masters = struct.unpack_from("<H", r.data, 8)[0], 32, []
    for _ in range(n):
        dev, use, _, classes, name = struct.unpack_from("<HHHHH", r.data, off)
        if use == 2:
            masters.append(dev)
        off += 12 + (name + 3 & ~3)
        for _ in range(classes):
            off += struct.unpack_from("<H", r.data, off + 2)[0] * 4
    for focus in (c.root_window, 1, 0, 1, c.root_window, 0, c.root_window, 1):
        c.send_request(struct.pack("<BBHIIBBxx", op, 21, 4, focus, 0, 0, max(masters)))
    sync(c)
    # grabs of it move the focus too: XI1 GrabDevice, core-style XIGrabDevice
    dev = max(masters)
    c.send_request(struct.pack("<BBHIIHBBBBxx", op, 13, 5, c.root_window, 0, 0, 1, 1, 0, dev))
    c.send_request(struct.pack("<BBHIB3x", op, 14, 3, 0, dev))
    c.send_request(struct.pack("<BBHIIIHBBBxHI", op, 51, 7, c.root_window, 0, 0, dev, 1, 1, 0, 1, 0))
    c.send_request(struct.pack("<BBHIHxx", op, 52, 3, 0, dev))
    c.send_request(struct.pack("<BBHIB3x", op, 20, 3, 0, dev))
    # the focus window goes, then the seat
    w = window(c, 0, 0, 10, 10, 0)
    c.send_request(struct.pack("<BBHIIBBxx", op, 21, 4, w, 2, 0, dev))
    c.send_request(struct.pack("<BxHI", 4, 2, w))
    sync(c)
    sync(connect(xserver, ROOT))
