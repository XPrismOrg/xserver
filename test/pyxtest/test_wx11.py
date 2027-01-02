# SPDX-License-Identifier: MIT
#
# WX11 (wx11/README.md): Wayland toplevels as X windows. Runs
# wx11 against the test server and wx11-test-client against wx11.
# Skipped unless wx11 is built (cargo build in wx11/, or WX11_DIR set to
# its target directory).

import contextlib
import fcntl
import os
import shutil
import socket
import struct
import subprocess
import tempfile
import time
from pathlib import Path

import pytest
from proto import xi, xtest
from xclient import Extension, RawX11Connection, X11Error
from ximserver import OVER_THE_SPOT, PRESS_MASK, RELEASE_MASK, SPACE, XimServer
from xserver import XServerProcess

TARGET = Path(os.environ.get("WX11_DIR", Path(__file__).parents[2] / "wx11" / "target" / "debug"))
WX11, CLIENT = TARGET / "wx11", TARGET / "wx11-test-client"

BUILT = WX11.exists() and CLIENT.exists()
if not BUILT and os.environ.get("WX11_REQUIRED") == "1":
    raise RuntimeError(f"WX11_REQUIRED is set but wx11 is not built in {TARGET}")
pytestmark = pytest.mark.skipif(not BUILT, reason=f"wx11 not built ({TARGET})")

X_GET_WINDOW_ATTRIBUTES, X_GET_GEOMETRY, X_QUERY_TREE = 3, 14, 15
X_GET_PROPERTY, X_SEND_EVENT, X_CONFIGURE_WINDOW = 20, 25, 12
X_CHANGE_PROPERTY = 18
X_GET_IMAGE, X_GET_INPUT_FOCUS = 73, 43
X_SET_INPUT_FOCUS = 42
X_KILL_CLIENT = 113
CLIENT_MESSAGE, CONFIGURE_NOTIFY = 33, 22
KEY_PRESS, KEY_RELEASE, BUTTON_PRESS, BUTTON_RELEASE, MOTION_NOTIFY = 2, 3, 4, 5, 6
# X keycodes (evdev + 8) and the evdev codes Wayland clients get
X_KEY_A, EV_KEY_A = 38, 30
X_SHIFT_L = 50
Z_PIXMAP = 2
CW_WIDTH, CW_HEIGHT = 1 << 2, 1 << 3
CW_STACK_MODE, STACK_ABOVE = 1 << 6, 0
CW_X, CW_Y = 1 << 0, 1 << 1


def _reply(conn, seq):
    while True:
        r = conn.recv_response(timeout=5.0)
        assert r is not None, "no answer from the server"
        assert not isinstance(r, X11Error), r
        if r.response_type == 1 and r.sequence == seq:
            return r


def _children(conn):
    r = _reply(conn, conn.send_request(struct.pack("<BxHI", X_QUERY_TREE, 2, conn.root_window)))
    n = struct.unpack_from("<H", r.data, 16)[0]
    return list(struct.unpack_from(f"<{n}I", r.data, 32))


def _property(conn, win, atom, type_=0):
    r = _reply(conn, conn.send_request(struct.pack("<BBHIIIII", X_GET_PROPERTY, 0, 6, win, atom,
                                                   type_, 0, 1024)))
    n = struct.unpack_from("<I", r.data, 16)[0]     # in units of the format
    return r.data[32:32 + n * r.data[1] // 8]


def _geometry(conn, win):
    r = _reply(conn, conn.send_request(struct.pack("<BxHI", X_GET_GEOMETRY, 2, win)))
    return struct.unpack_from("<HH", r.data, 16)


def _pixel(conn, win, x, y):
    r = _reply(conn, conn.send_request(struct.pack("<BBHIhhHHI", X_GET_IMAGE, Z_PIXMAP, 5, win,
                                                   x, y, 1, 1, 0xFFFFFFFF)))
    return struct.unpack_from("<I", r.data, 32)[0] & 0xFFFFFF


def _window_named(conn, title, timeout=5.0):
    """the window whose WM_NAME is title (str, or bytes as stored)"""
    want = title if isinstance(title, bytes) else title.encode()
    wm_name = conn.intern_atom("WM_NAME")
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        for w in _children(conn):
            if _property(conn, w, wm_name) == want:
                return w
        time.sleep(0.05)
    return None


class Proc:
    """a process whose stdout lines we wait for"""

    def __init__(self, args, env):
        self.p = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.buf = b""
        self.pending = []           # lines read while waiting for another

    def line(self, timeout=10.0):
        """the next stdout line, or None after timeout or at the end.
        Reads the pipe directly: a buffered readline() could hold lines
        that select() then no longer sees."""
        import select
        end = time.monotonic() + timeout
        while b"\n" not in self.buf:
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.p.stdout], [], [], left)[0]:
                return None
            chunk = os.read(self.p.stdout.fileno(), 4096)
            if not chunk:
                return None
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return line.decode().strip()

    def wait_for(self, want, timeout=10.0):
        """wait for the line want; lines read before it stay pending, so
        that a later wait_for still finds them"""
        if want in self.pending:
            self.pending.remove(want)
            return
        end = time.monotonic() + timeout
        seen = []
        while time.monotonic() < end:
            line = self.line(end - time.monotonic())
            if line is None:
                break
            if line == want:
                self.pending.extend(seen)
                return
            seen.append(line)
        self.pending.extend(seen)
        raise AssertionError(f"no {want!r} (saw {self.pending}; stderr: {self.stderr()})")

    def heard(self, timeout=0.5):
        """every line pending or arriving within timeout"""
        out, self.pending = self.pending, []
        while (line := self.line(timeout)) is not None:
            out.append(line)
        return out

    def stderr(self):
        if self.p.poll() is None:
            return "(running)"
        return self.p.stderr.read().decode(errors="replace")

    def stop(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.p.kill()


@pytest.fixture
def wx11_env():
    """extra environment for wx11 (tests parametrize it)"""
    return {}


@pytest.fixture
def wx11(xserver, wx11_env):
    """wx11 on the test server; yields the environment for clients"""
    runtime = tempfile.mkdtemp(prefix="wx11-")      # short: AF_UNIX paths
    env = dict(os.environ, DISPLAY=f":{xserver.display_num}", XDG_RUNTIME_DIR=runtime)
    env.pop("WAYLAND_DISPLAY", None)
    proc = Proc([str(WX11)], dict(env, **wx11_env))
    line = proc.line()
    assert line and line.startswith("WAYLAND_DISPLAY="), (line, proc.stderr())
    env["WAYLAND_DISPLAY"] = line.split("=", 1)[1]
    yield env
    proc.stop()
    shutil.rmtree(runtime, ignore_errors=True)


@pytest.fixture
def client(wx11):
    procs = []

    def start(*args):
        p = Proc([str(CLIENT), *args], wx11)
        procs.append(p)
        return p
    yield start
    for p in procs:
        p.stop()


def test_toplevel_is_an_x_window(xserver, client):
    c = client("--title", "Hello WX11", "--app-id", "org.example.Hello",
               "--color", "00ff00", "--size", "64x48")
    c.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    win = _window_named(conn, "Hello WX11")
    assert win, "no X window for the toplevel"
    assert _geometry(conn, win) == (64, 48)
    assert _property(conn, win, conn.intern_atom("_NET_WM_NAME")) == b"Hello WX11"
    assert _property(conn, win, conn.intern_atom("WM_CLASS")) == \
        b"org.example.Hello\0org.example.Hello\0"
    assert _pixel(conn, win, 10, 10) == 0x00ff00


def test_the_x_screen_is_an_output(xserver, client):
    """Clients get one wl_output, the X screen, and are told their
    window is on it (some, like foot, will not start without one)"""
    c, _win = _shown(xserver, client, "on an output")
    conn = RawX11Connection(xserver.display_num)
    root = conn.root_window
    w, h = _geometry(conn, root)
    c.wait_for(f"output {w} {h}")
    seen = c.heard(1.0)         # with the lines read before the mode
    assert any(line.startswith("output size ") for line in seen), seen
    assert "surface enter output" in seen, seen


def test_unicode_title(xserver, client):
    c = client("--title", "Zażółć ✓")
    c.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    # WM_NAME is Latin-1 (ó is, ż ł ć ✓ become "?"); _NET_WM_NAME UTF-8
    win = _window_named(conn, b"Za?\xf3?? ?")
    assert win
    assert _property(conn, win, conn.intern_atom("_NET_WM_NAME")) == "Zażółć ✓".encode()


def test_window_manager_resizes(xserver, client):
    c = client("--title", "resize me")
    c.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    win = _window_named(conn, "resize me")
    conn.send_request(struct.pack("<BxHIHxxII", X_CONFIGURE_WINDOW, 5, win,
                                  CW_WIDTH | CW_HEIGHT, 120, 90))
    c.wait_for("configure 120 90")
    c.wait_for("drawn 120 90")
    assert _geometry(conn, win) == (120, 90)
    # "drawn" is WX11's frame callback; the server may not have drawn yet
    end = time.monotonic() + 5
    while _pixel(conn, win, 110, 80) != 0xff0000 and time.monotonic() < end:
        time.sleep(0.05)
    assert _pixel(conn, win, 110, 80) == 0xff0000


def test_window_manager_closes(xserver, client):
    c = client("--title", "close me")
    c.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    win = _window_named(conn, "close me")
    wm_protocols = conn.intern_atom("WM_PROTOCOLS")
    wm_delete = conn.intern_atom("WM_DELETE_WINDOW")
    event = struct.pack("<BBHII5I", CLIENT_MESSAGE, 32, 0, win, wm_protocols, wm_delete, 0, 0, 0, 0)
    conn.send_request(struct.pack("<BBHII", X_SEND_EVENT, 0, 11, win, 0) + event)
    c.wait_for("closed")
    c.p.wait(timeout=5)
    end = time.monotonic() + 5
    while win in _children(conn) and time.monotonic() < end:
        time.sleep(0.05)
    assert win not in _children(conn)


def test_two_clients_two_windows(xserver, client):
    a = client("--title", "first", "--color", "0000ff")
    b = client("--title", "second", "--color", "ffff00")
    a.wait_for("drawn 64 48")
    b.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    wa, wb = _window_named(conn, "first"), _window_named(conn, "second")
    assert wa and wb and wa != wb
    # both open at 0, 0: raising one covers the other. Without a compositor
    # X then loses the covered contents, and WX11 must repaint on Expose
    for win, color in [(wa, 0x0000ff), (wb, 0xffff00), (wa, 0x0000ff)]:
        conn.send_request(struct.pack("<BxHIHxxI", X_CONFIGURE_WINDOW, 4, win,
                                      CW_STACK_MODE, STACK_ABOVE))
        end = time.monotonic() + 5
        while _pixel(conn, win, 5, 5) != color and time.monotonic() < end:
            time.sleep(0.05)
        assert _pixel(conn, win, 5, 5) == color


def _ends(proc, timeout=5.0):
    """whether proc ends by itself"""
    try:
        proc.p.wait(timeout)
    except subprocess.TimeoutExpired:
        return False
    return True


def test_wx11_ends_with_its_server(xserver):
    """Without anything to send, too: a WX11 left behind would keep the name
    of its socket from the one of the next session."""
    runtime = tempfile.mkdtemp(prefix="wx11-")
    server = XServerProcess(server_type="xvfb", asan=xserver.asan)
    server.start()
    proc = Proc([str(WX11)], dict(os.environ, DISPLAY=f":{server.display_num}", XDG_RUNTIME_DIR=runtime))
    try:
        assert (proc.line() or "").startswith("WAYLAND_DISPLAY="), proc.stderr()
        server.stop()
        assert _ends(proc), "WX11 still runs"
        assert "lost the X server" in proc.stderr()
    finally:
        proc.stop()
        server.stop()
        shutil.rmtree(runtime, ignore_errors=True)


def test_a_killed_client_ends(xserver, client):
    """xkill ends the application, and only that one"""
    conn = RawX11Connection(xserver.display_num)
    doomed, other = client("--title", "doomed"), client("--title", "other")
    win = _window_named(conn, "doomed")
    assert win and _window_named(conn, "other")
    conn.send_request(struct.pack("<BxHI", X_KILL_CLIENT, 2, win))
    assert _ends(doomed), "the Wayland client still runs without its window"
    assert other.p.poll() is None
    late = client("--title", "late")
    assert _window_named(conn, "late"), late.stderr()


class Input:
    """XTest input from a separate (unconfined) client"""

    def __init__(self, xserver, auth=None):
        self.c = RawX11Connection(xserver.display_num, auth=auth)
        self.op = self.c.query_extension("XTEST").opcode

    def fake(self, type_, detail=0, x=0, y=0):
        self.c.send_request(xtest.FakeInputRequest(opcode=self.op, type=type_, detail=detail,
                                                   root=self.c.root_window, root_x=x, root_y=y))

    def key(self, code):
        self.fake(KEY_PRESS, code)
        self.fake(KEY_RELEASE, code)

    def focus(self, win):
        self.c.send_request(struct.pack("<BBHII", X_SET_INPUT_FOCUS, 1, 3, win, 0))
        _reply(self.c, self.c.send_request(struct.pack("<BxH", X_GET_INPUT_FOCUS, 1)))


def _shown(xserver, client, title, *args):
    c = client("--title", title, *args)
    c.wait_for("drawn 64 48")
    conn = RawX11Connection(xserver.display_num)
    win = _window_named(conn, title)
    assert win
    return c, win


def test_keyboard_follows_x_focus(xserver, client):
    c, win = _shown(xserver, client, "typing")
    inp = Input(xserver)
    inp.focus(win)
    c.wait_for("keyboard enter")
    inp.key(X_KEY_A)
    c.wait_for(f"key {EV_KEY_A} pressed")
    c.wait_for(f"key {EV_KEY_A} released")


def test_keymap_and_modifiers(xserver, client):
    c, win = _shown(xserver, client, "shift")
    c.wait_for("keymap")
    inp = Input(xserver)
    inp.focus(win)
    inp.fake(KEY_PRESS, X_SHIFT_L)
    c.wait_for("modifiers 1")              # Shift is the first modifier
    inp.fake(KEY_RELEASE, X_SHIFT_L)
    c.wait_for("modifiers 0")


def test_keys_go_to_the_focused_toplevel_only(xserver, client):
    a, wa = _shown(xserver, client, "left")
    b, wb = _shown(xserver, client, "right")
    inp = Input(xserver)
    inp.focus(wa)
    a.wait_for("keyboard enter")
    inp.focus(wb)
    a.wait_for("keyboard leave")
    b.wait_for("keyboard enter")
    inp.key(X_KEY_A)
    b.wait_for(f"key {EV_KEY_A} pressed")
    # a heard no key after leaving
    assert not [line for line in a.heard() if line.startswith("key ")]


def test_pointer_motion_buttons_and_wheel(xserver, client):
    c, win = _shown(xserver, client, "pointing")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=10, y=20)     # the window is at 0,0
    c.wait_for("pointer enter 10 20")
    inp.fake(MOTION_NOTIFY, x=30, y=40)
    c.wait_for("motion 30 40")
    inp.fake(BUTTON_PRESS, 1)
    c.wait_for("button 0x110 pressed")      # BTN_LEFT
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("button 0x110 released")
    inp.fake(BUTTON_PRESS, 3)
    inp.fake(BUTTON_RELEASE, 3)
    c.wait_for("button 0x111 pressed")      # BTN_RIGHT
    inp.fake(BUTTON_PRESS, 5)
    inp.fake(BUTTON_RELEASE, 5)
    c.wait_for("axis vertical 15")          # a wheel step down
    inp.fake(MOTION_NOTIFY, x=500, y=500)   # off the window
    c.wait_for("pointer leave")


@pytest.mark.xorg_only
class TestTouchscreen:
    """Use Xorg's inputtest driver with a dummy screen, without physical input."""

    @pytest.fixture
    def touch_socket(self):
        # UNIX socket paths must fit in sockaddr_un even with a long pytest temp path.
        with tempfile.TemporaryDirectory(prefix="wx11-touch-") as runtime:
            yield Path(runtime) / "input.sock"

    @pytest.fixture
    def xserver_args(self, touch_socket, tmp_path):
        modules = os.environ.get("WX11_TOUCH_MODULE_PATH")
        if not modules:
            pytest.skip("set WX11_TOUCH_MODULE_PATH to the Xorg dummy and inputtest module paths")
        conf = tmp_path / "xorg.conf"
        conf.write_text(f'''
Section "Files"
    ModulePath "{modules}"
EndSection
Section "ServerFlags"
    Option "AutoAddDevices" "false"
    Option "AutoAddGPU" "false"
EndSection
Section "InputDevice"
    Identifier "Test Touchscreen"
    Driver "inputtest"
    Option "SocketPath" "{touch_socket}"
    Option "DeviceType" "Touch"
EndSection
Section "Device"
    Identifier "Dummy Video"
    Driver "dummy"
EndSection
Section "Monitor"
    Identifier "Dummy Monitor"
    HorizSync 30-80
    VertRefresh 50-75
EndSection
Section "Screen"
    Identifier "Dummy Screen"
    Device "Dummy Video"
    Monitor "Dummy Monitor"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Modes "800x600"
        Virtual 800 600
    EndSubSection
EndSection
Section "ServerLayout"
    Identifier "Touch Test"
    Screen "Dummy Screen"
    InputDevice "Test Touchscreen" "SendCoreEvents"
EndSection
''')
        return ["-config", str(conf), "-configdir", "/dev/null", "-seat", "wx11-test",
                "-logverbose", "5"]

    @pytest.fixture
    def touchscreen(self, xserver, touch_socket):
        # Wire layout from xf86-input-inputtest-protocol.h. The UNIX socket
        # carries native C structs, including padding before the double arrays.
        event = struct.Struct("@IIIII8s64d64d")
        @contextlib.contextmanager
        def connect():
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(5)
                sock.connect(str(touch_socket))
                with sock.makefile("rb") as responses:
                    sock.sendall(struct.pack("@IIHH", 12, 0, 1, 0))
                    length, kind, major, _ = struct.unpack("@IIHH", responses.read(12))
                    assert (length, kind, major) == (12, 0, 1)

                    def send(kind, contact, x, y, sync=True):
                        # The inputtest driver's absolute axes run from 0 to 65535.
                        axes = [(x + 0.25) * 65535 / 800, (y + 0.25) * 65535 / 600]
                        sock.sendall(event.pack(event.size, 6, contact, kind, 0,
                                                b"\x03", *axes, *([0.0] * 126)))
                        if not sync:
                            return
                        sock.sendall(struct.pack("@II", 8, 1))
                        assert struct.unpack("@II", responses.read(8)) == (8, 1)

                    yield send

        return connect

    @pytest.fixture
    def touch(self, touchscreen):
        with touchscreen() as send:
            yield send

    def test_multitouch_and_subsurface_coordinates(self, xserver, client, touch):
        c, _ = _shown(xserver, client, "touch target", "--touch",
                      "--subsurface", "20x10+30+20")
        other, window = _shown(xserver, client, "second touch target", "--touch")
        _move(xserver, window, 100, 0)
        c.wait_for("touch ready")
        other.wait_for("touch ready")
        touch(18, 123, 35, 24)  # XI_TouchBegin
        c.wait_for("touch down 0 subsurface 5 4")
        c.wait_for("touch frame")
        touch(18, 456, 118, 16)
        other.wait_for("touch down 1 toplevel 18 16")
        touch(19, 123, 52, 35)  # XI_TouchUpdate, outside the initial target
        c.wait_for("touch motion 0 22 15")
        touch(20, 456, 118, 16)  # XI_TouchEnd
        other.wait_for("touch up 1")
        touch(20, 123, 52, 35)
        c.wait_for("touch up 0")
        assert not any(line.startswith("button ") for line in c.heard() + other.heard())

    def test_pointer_only_client_receives_touch_as_a_click(self, xserver, client, touch):
        c, _ = _shown(xserver, client, "pointer target")
        touch(18, 42, 18, 16)
        assert not any(line.startswith("button ") for line in c.heard(timeout=0.1))
        touch(20, 42, 18, 16)
        c.wait_for("button 0x110 pressed")
        c.wait_for("button 0x110 released")

    def test_press_and_hold_right_clicks_on_release(self, xserver, client, touch):
        c, _ = _shown(xserver, client, "hold target")
        touch(18, 42, 18, 16)
        time.sleep(0.8)
        assert not any(line.startswith("button ") for line in c.heard(timeout=0.05))
        touch(20, 42, 18, 16)
        c.wait_for("button 0x111 pressed")
        c.wait_for("button 0x111 released")
        assert not any(line.startswith("button 0x110 ") for line in c.heard(timeout=0.1))

    def test_moving_a_finger_starts_a_left_drag(self, xserver, client, touch):
        c, _ = _shown(xserver, client, "drag target")
        touch(18, 42, 18, 16)
        touch(19, 42, 38, 16)
        c.wait_for("button 0x110 pressed")
        touch(19, 42, 42, 20)
        c.wait_for("motion 42 20")
        touch(20, 42, 42, 20)
        c.wait_for("button 0x110 released")

    def test_touch_feedback_is_translucent_and_passes_through_touch(self, xserver, client, touch):
        c, window = _shown(xserver, client, "feedback target", "--touch")
        _move(xserver, window, 100, 110)
        conn = RawX11Connection(xserver.display_num)
        owner = conn.create_window()
        selection = conn.intern_atom("_NET_WM_CM_S0")
        conn.send_request(struct.pack("<BxHIII", 22, 4, owner, selection, 0))
        owner_reply = _reply(conn, conn.send_request(struct.pack("<BxHI", 23, 2, selection)))
        assert struct.unpack_from("<I", owner_reply.data, 8)[0] == owner
        composite = conn.query_extension("Composite").opcode
        _reply(conn, conn.send_request(struct.pack("<BBHII", composite, 0, 3, 0, 4)))
        conn.send_request(struct.pack("<BBHIB3x", composite, 2, 3, conn.root_window, 1))
        before = set(_children(conn))

        touch(18, 42, 118, 126)
        c.wait_for("touch down 0 toplevel 18 16")
        overlay, = set(_children(conn)) - before
        time.sleep(0.15)

        def alpha_at(x, y):
            pixel = _reply(conn, conn.send_request(struct.pack(
                "<BBHIhhHHI", X_GET_IMAGE, Z_PIXMAP, 5, overlay, x, y, 1, 1, 0xFFFFFFFF)))
            return struct.unpack_from("<I", pixel.data, 32)[0] >> 24

        assert 10 < alpha_at(96, 96) < 110, "contact indicator should be translucent"
        assert 0 < alpha_at(96, 68) < 110, "hold ring should already be filling"
        assert alpha_at(96, 124) == 0, "hold ring should still be incomplete"

        touch(19, 42, 150, 135)
        c.wait_for("touch motion 0 50 25")
        end = time.monotonic() + 0.12
        while (trail_alpha := alpha_at(64, 87)) == 0 and time.monotonic() < end:
            time.sleep(0.01)
        assert 0 < trail_alpha < 70, "the old contact position should leave a faint trail"

        touch(18, 17, 126, 130)
        c.wait_for("touch down 1 toplevel 26 20")
        assert len(set(_children(conn)) - before) == 2
        touch(20, 42, 150, 135)
        touch(20, 17, 126, 130)
        end = time.monotonic() + 2
        while set(_children(conn)) != before and time.monotonic() < end:
            time.sleep(0.05)
        assert set(_children(conn)) == before

    @pytest.mark.parametrize("how", ["grab", "detach"])
    def test_touch_feedback_goes_when_the_device_is_detached(self, xserver, client, touch, how):
        """The master does not hear of the finger going up then; the effect
        stayed on the screen."""
        c, window = _shown(xserver, client, "detached target", "--touch")
        _move(xserver, window, 100, 110)
        conn = RawX11Connection(xserver.display_num)
        owner = conn.create_window()
        selection = conn.intern_atom("_NET_WM_CM_S0")
        conn.send_request(struct.pack("<BxHIII", 22, 4, owner, selection, 0))
        opcode = conn.query_extension(Extension.XI).opcode
        _reply(conn, conn.send_request(xi.XIQueryVersionRequest(opcode, 2, 2)))
        device = self._touchscreen_id(conn, opcode)
        before = set(_children(conn))
        touch(18, 42, 118, 126)
        c.wait_for("touch down 0 toplevel 18 16")
        assert len(set(_children(conn)) - before) == 1
        if how == "grab":       # XIGrabDevice: async, button presses
            grab = _reply(conn, conn.send_request(struct.pack(
                "<BBHIIIHBBBxHI", opcode, 51, 7, conn.root_window, 0, 0, device, 1, 1, 0, 1,
                1 << 4)))
            assert grab.data[8] == 0
        else:                   # XIChangeHierarchy: XIDetachSlave
            conn.send_request(struct.pack("<BBHB3xHHHxx", opcode, 43, 4, 1, 4, 2, device))
            c.wait_for("touch up 0")
        # Detached, the touch has ended already: the server has no event for this
        # one, and the driver only answers a sync after it processed an event.
        touch(20, 42, 118, 126, sync=how == "grab")
        end = time.monotonic() + 2
        while set(_children(conn)) != before and time.monotonic() < end:
            time.sleep(0.05)
        assert set(_children(conn)) == before
        assert "BUG:" not in xserver._stderr_path.read_text()

    @staticmethod
    def _touchscreen_id(conn, opcode):
        devices = _reply(conn, conn.send_request(struct.pack("<BBHHxx", opcode, 48, 2, 0)))
        count = struct.unpack_from("<H", devices.data, 8)[0]
        offset = 32
        for _ in range(count):
            device, _, _, classes, name_len = struct.unpack_from("<5H", devices.data, offset)
            offset += 12
            if devices.data[offset:offset + name_len] == b"Test Touchscreen":
                return device
            offset += (name_len + 3) & ~3
            for _ in range(classes):
                offset += 4 * struct.unpack_from("<H", devices.data, offset + 2)[0]
        pytest.fail("inputtest touchscreen is missing")

    def test_device_can_be_disabled_and_enabled(self, xserver, client, touchscreen):
        c, _ = _shown(xserver, client, "touch capability", "--touch")
        pointer, window = _shown(xserver, client, "cancelled press target")
        _move(xserver, window, 100, 0)
        c.wait_for("touch ready")
        conn = RawX11Connection(xserver.display_num)
        opcode = conn.query_extension(Extension.XI).opcode
        _reply(conn, conn.send_request(xi.XIQueryVersionRequest(opcode, 2, 2)))
        device = self._touchscreen_id(conn, opcode)
        enabled = conn.intern_atom("Device Enabled")
        integer = conn.intern_atom("INTEGER")

        def set_enabled(on):
            conn.send_request(xi.XIChangePropertyRequest(
                opcode, device, enabled, integer, format=8, data=bytes([on])))
            _reply(conn, conn.send_request(struct.pack("<BxH", X_GET_INPUT_FOCUS, 1)))

        with touchscreen() as touch:
            touch(18, 123, 118, 16)
            set_enabled(False)
            c.wait_for("touch unavailable")
            assert not any(line.startswith("button ") for line in pointer.heard(timeout=0.1))
        set_enabled(True)
        c.wait_for("touch ready")
        with touchscreen() as touch:
            touch(18, 123, 18, 16)
            c.wait_for("touch down 0 toplevel 18 16")
            touch(20, 123, 18, 16)
            c.wait_for("touch up 0")


def test_focus_to_an_x_window_leaves_wayland(xserver, client):
    c, win = _shown(xserver, client, "losing focus")
    inp = Input(xserver)
    inp.focus(win)
    c.wait_for("keyboard enter")
    inp.focus(inp.c.root_window)        # focus leaves for a non-Wayland window
    c.wait_for("keyboard leave")
    inp.key(X_KEY_A)
    assert not [line for line in c.heard() if line.startswith("key ")]


def _place(conn, win):
    """x, y, width, height of win"""
    r = _reply(conn, conn.send_request(struct.pack("<BxHI", X_GET_GEOMETRY, 2, win)))
    return struct.unpack_from("<hhHH", r.data, 12)


def _override_redirect(conn, win):
    r = _reply(conn, conn.send_request(struct.pack("<BxHI", X_GET_WINDOW_ATTRIBUTES, 2, win)))
    return r.data[27] == 1


def _popup_window(conn, host, timeout=5.0):
    """the window shown next to host (the popup)"""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        others = [w for w in _children(conn) if w != host and _override_redirect(conn, w)]
        if others:
            return others[-1]
        time.sleep(0.05)
    return None


def test_popup_is_an_override_redirect_window(xserver, client):
    c, host = _shown(xserver, client, "menu host", "--popup", "30x20+10+5",
                     "--popup-color", "00ffff")
    c.wait_for("popup configure 10 5 30 20")
    c.wait_for("popup drawn")
    conn = RawX11Connection(xserver.display_num)
    popup = _popup_window(conn, host)
    assert popup, "no X window for the popup"
    assert not _override_redirect(conn, host)
    assert _place(conn, popup) == (10, 5, 30, 20)     # the host is at 0, 0
    assert _pixel(conn, popup, 3, 3) == 0x00ffff


def test_grabbing_popup_gets_input_and_closes_on_click_outside(xserver, client):
    c, host = _shown(xserver, client, "menu", "--popup", "30x20+10+5", "--grab")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=5, y=5)
    c.wait_for("pointer enter 5 5")
    inp.fake(BUTTON_PRESS, 1)               # opens the menu, grabbing
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("popup drawn")
    c.wait_for("keyboard enter popup")
    conn = RawX11Connection(xserver.display_num)
    popup = _popup_window(conn, host)
    assert popup
    inp.fake(MOTION_NOTIFY, x=20, y=10)     # into the popup
    c.wait_for("pointer enter popup 10 5")
    inp.fake(BUTTON_PRESS, 1)               # a click inside keeps it open
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("button 0x110 released")
    assert "popup done" not in c.heard()
    inp.fake(MOTION_NOTIFY, x=300, y=300)   # off every window
    inp.fake(BUTTON_PRESS, 1)
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("popup done")
    end = time.monotonic() + 5
    while popup in _children(conn) and time.monotonic() < end:
        time.sleep(0.05)
    assert popup not in _children(conn)
    c.wait_for("keyboard enter")            # back to the window


def _clipboard_text(conn, target_name):
    """paste CLIPBOARD as target_name from an X client"""
    from test_clipboard_grants import _received
    win = conn.create_window()
    clip, target = conn.intern_atom("CLIPBOARD"), conn.intern_atom(target_name)
    prop = conn.intern_atom("WX11_TEST")
    conn.send_request(struct.pack("<BxHIIIII", 24, 6, win, clip, target, prop, 0))
    return _received(conn, win, prop)


def _wait_owner(conn, timeout=5.0):
    from test_clipboard_grants import _owner
    clip = conn.intern_atom("CLIPBOARD")
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if _owner(conn, clip):
            return True
        time.sleep(0.05)
    return False


def test_wayland_copy_pastes_in_x(xserver, client):
    c, win = _shown(xserver, client, "copier", "--copy", "hello from wayland ✓")
    Input(xserver).focus(win)
    c.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_owner(conn), "WX11 did not take CLIPBOARD"
    assert _clipboard_text(conn, "UTF8_STRING") == "hello from wayland ✓".encode()
    c.wait_for("sent")
    # STRING is Latin-1: ✓ is not in it
    assert _clipboard_text(conn, "STRING") == b"hello from wayland ?"


def test_x_copy_pastes_in_wayland(xserver, client):
    from test_clipboard_grants import _answer, _set_owner
    owner = RawX11Connection(xserver.display_num)
    owner_win = owner.create_window()
    _set_owner(owner, owner_win, owner.intern_atom("CLIPBOARD"))
    c, win = _shown(xserver, client, "paster", "--paste")
    Input(xserver).focus(win)           # the focused client sees the clipboard
    c.wait_for("keyboard enter")
    assert _answer(owner, "hello from X ✓".encode()), "WX11 did not ask the X owner"
    c.wait_for("pasted hello from X ✓")


def test_x_copy_after_wayland_copy_takes_over(xserver, client):
    from test_clipboard_grants import _answer, _set_owner
    a, wa = _shown(xserver, client, "first copier", "--copy", "old")
    inp = Input(xserver)
    inp.focus(wa)
    a.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_owner(conn)
    owner_win = conn.create_window()
    _set_owner(conn, owner_win, conn.intern_atom("CLIPBOARD"))   # an X client copies
    b, wb = _shown(xserver, client, "second paster", "--paste")
    inp.focus(wb)
    assert _answer(conn, b"new"), "WX11 kept offering the old Wayland text"
    b.wait_for("pasted new")


def _depth(conn, win):
    r = _reply(conn, conn.send_request(struct.pack("<BxHI", X_GET_GEOMETRY, 2, win)))
    return r.data[1]


def _argb(conn, win, x, y):
    r = _reply(conn, conn.send_request(struct.pack("<BBHIhhHHI", X_GET_IMAGE, Z_PIXMAP, 5, win,
                                                   x, y, 1, 1, 0xFFFFFFFF)))
    return struct.unpack_from("<I", r.data, 32)[0]


def test_alpha_buffer_gets_an_argb_window(xserver, client):
    # half-transparent red, premultiplied
    c, win = _shown(xserver, client, "glass", "--alpha", "--color", "80800000")
    conn = RawX11Connection(xserver.display_num)
    assert _depth(conn, win) == 32
    assert _argb(conn, win, 5, 5) == 0x80800000


def test_opaque_buffer_keeps_the_screen_depth(xserver, client):
    c, win = _shown(xserver, client, "solid", "--color", "00ff00")
    conn = RawX11Connection(xserver.display_num)
    assert _depth(conn, win) == 24
    assert _pixel(conn, win, 5, 5) == 0x00ff00


def test_each_wayland_client_is_its_own_x_client(xserver, client):
    """XPrism must see every Wayland application as a client of its own
    (permissions, prompts, audit), not all of them as WX11"""
    a, wa = _shown(xserver, client, "app one")
    b, wb = _shown(xserver, client, "app two")
    conn = RawX11Connection(xserver.display_num)
    mask = conn._resource_id_mask
    assert wa & ~mask != wb & ~mask, "both windows belong to one X client"
    net_wm_pid = conn.intern_atom("_NET_WM_PID")
    assert _cardinal(conn, wa, net_wm_pid) == a.p.pid
    assert _cardinal(conn, wb, net_wm_pid) == b.p.pid


def _cardinal(conn, win, atom):
    """a 32-bit property's first value"""
    r = _reply(conn, conn.send_request(struct.pack("<BBHIIIII", X_GET_PROPERTY, 0, 6, win, atom,
                                                   0, 0, 1)))
    assert r.data[1] == 32, "not a 32-bit property"
    return struct.unpack_from("<I", r.data, 32)[0]


def test_killed_client_takes_its_x_connection_along(xserver, client):
    conn = RawX11Connection(xserver.display_num)
    before = set(_children(conn))
    c, win = _shown(xserver, client, "doomed")
    # its X connection made the window and a selection window of its own
    assert len(set(_children(conn)) - before) == 2
    c.p.kill()                      # no xdg_toplevel.destroy: just gone
    end = time.monotonic() + 5
    while set(_children(conn)) != before and time.monotonic() < end:
        time.sleep(0.05)
    # both are gone: the connection was closed, not only the window
    assert set(_children(conn)) == before


class TestSandbox:
    """A client that comes through a wp_security_context_v1 listener gets
    its X connection on --sandbox-display: here an xns-listen socket, so it
    lands in that XPrism namespace."""

    @pytest.fixture
    def xserver_args(self, tmp_path):
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        conf = tmp_path / "ns.conf"
        conf.write_text(f"auth {COOKIE_PROTO.decode()} {ROOT_COOKIE.hex()}\n")
        return ["-namespace", str(conf)]

    def _namespace_of(self, manager, opcode, xid):
        from test_xns_listen import X_XNS_GET_CLIENT_INFO
        manager.send_request(struct.pack("<BBHI", opcode, X_XNS_GET_CLIENT_INFO, 2, xid))
        r = manager.recv_response(timeout=5.0)
        assert r is not None and not isinstance(r, X11Error), r
        ns_len, app_len = struct.unpack_from("<HH", r.data, 16)
        off = 32 + ns_len + (-ns_len % 4)
        return r.data[32:32 + ns_len].decode(), r.data[off:off + app_len].decode()

    def test_sandboxed_client_lands_in_the_namespace(self, xserver, tmp_path):
        from test_xns_listen import _manager, _start, _xauth_file
        os.environ.setdefault("XSERVER_BUILDDIR", str(Path(__file__).parents[2] / "build"))
        env = dict(os.environ, DISPLAY=f":{xserver.display_num}",
                   XAUTHORITY=_xauth_file(tmp_path / "xauth", xserver.display_num))
        sock = tmp_path / "sandbox.sock"
        xns = _start(["-n", "sandbox1", "--create", "--app-id", "org.example.Boxed",
                      str(sock)], env)
        runtime = tempfile.mkdtemp(prefix="wx11-")
        env["XDG_RUNTIME_DIR"] = runtime
        env.pop("WAYLAND_DISPLAY", None)
        procs = [Proc([str(WX11), "--sandbox-display", str(sock)], env)]
        try:
            line = procs[0].line()
            assert line and line.startswith("WAYLAND_DISPLAY="), (line, procs[0].stderr())
            env["WAYLAND_DISPLAY"] = line.split("=", 1)[1]
            boxed = Proc([str(CLIENT), "--title", "boxed",
                          "--security-context", "org.example.Boxed"], env)
            free = Proc([str(CLIENT), "--title", "free"], env)
            procs += [boxed, free]
            boxed.wait_for("drawn 64 48")
            free.wait_for("drawn 64 48")

            manager, opcode = _manager(xserver)
            boxed_win, free_win = _window_named(manager, "boxed"), _window_named(manager, "free")
            if not (boxed_win and free_win):
                procs[0].stop()
                pytest.fail(f"windows {boxed_win} {free_win}; wx11: {procs[0].stderr()}")
            assert self._namespace_of(manager, opcode, boxed_win) == \
                ("sandbox1", "org.example.Boxed")
            assert self._namespace_of(manager, opcode, free_win)[0] == "root"
        finally:
            for p in reversed(procs):
                p.stop()
            xns.terminate()
            xns.wait(timeout=5)
            shutil.rmtree(runtime, ignore_errors=True)


    @contextlib.contextmanager
    def _sandbox(self, xserver, tmp_path, *listen_args):
        """wx11 with --sandbox-display on a new xns-listen namespace
        "sandbox2" (listen_args: its grants); yields the client env"""
        from test_xns_listen import _start, _xauth_file
        os.environ.setdefault("XSERVER_BUILDDIR", str(Path(__file__).parents[2] / "build"))
        env = dict(os.environ, DISPLAY=f":{xserver.display_num}",
                   XAUTHORITY=_xauth_file(tmp_path / "xauth", xserver.display_num))
        sock = tmp_path / "sandbox2.sock"
        xns = _start(["-n", "sandbox2", "--create", "--app-id", "org.example.Boxed",
                      *listen_args, str(sock)], env)
        runtime = tempfile.mkdtemp(prefix="wx11-")
        env["XDG_RUNTIME_DIR"] = runtime
        env.pop("WAYLAND_DISPLAY", None)
        self.procs = [Proc([str(WX11), "--sandbox-display", str(sock)], env)]
        try:
            line = self.procs[0].line()
            assert line and line.startswith("WAYLAND_DISPLAY="), (line, self.procs[0].stderr())
            env["WAYLAND_DISPLAY"] = line.split("=", 1)[1]
            yield env
        finally:
            for p in reversed(self.procs):
                p.stop()
            xns.terminate()
            xns.wait(timeout=5)
            shutil.rmtree(runtime, ignore_errors=True)

    def _boxed(self, xserver, env, title, *args):
        c = Proc([str(CLIENT), "--title", title,
                  "--security-context", "org.example.Boxed", *args], env)
        self.procs.append(c)
        c.wait_for("drawn 64 48")
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        auth = (COOKIE_PROTO, ROOT_COOKIE)
        win = _window_named(RawX11Connection(xserver.display_num, auth=auth), title)
        assert win
        Input(xserver, auth).focus(win)
        return c

    def test_sandboxed_copy_stays_in_the_namespace(self, xserver, tmp_path):
        """without clipboard.write, a sandboxed Wayland client's copy is
        the namespace's, not the session's"""
        from test_clipboard_grants import _owner
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        with self._sandbox(xserver, tmp_path) as env:
            c = self._boxed(xserver, env, "boxed copier", "--copy", "boxed secret")
            c.wait_for("copied")
            time.sleep(0.5)
            session = RawX11Connection(xserver.display_num, auth=(COOKIE_PROTO, ROOT_COOKIE))
            assert _owner(session, session.intern_atom("CLIPBOARD")) == 0

    def test_sandboxed_paste_gets_no_session_clipboard(self, xserver, tmp_path):
        """without clipboard.read, the session's clipboard owner is never
        asked, and the paste is empty"""
        from test_clipboard_grants import _answer, _set_owner
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        with self._sandbox(xserver, tmp_path) as env:
            owner = RawX11Connection(xserver.display_num, auth=(COOKIE_PROTO, ROOT_COOKIE))
            _set_owner(owner, owner.create_window(), owner.intern_atom("CLIPBOARD"))
            c = self._boxed(xserver, env, "boxed paster", "--paste")
            assert not _answer(owner, b"session secret"), "the session owner was asked"
            c.wait_for("pasted")

    def test_granted_sandbox_shares_the_clipboard(self, xserver, tmp_path):
        """with clipboard.read and clipboard.write it works both ways"""
        from test_clipboard_grants import _answer, _set_owner
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        with self._sandbox(xserver, tmp_path, "--grant", "clipboard.read,clipboard.write") as env:
            session = RawX11Connection(xserver.display_num, auth=(COOKIE_PROTO, ROOT_COOKIE))
            c = self._boxed(xserver, env, "boxed sharer", "--copy", "from the box")
            c.wait_for("copied")
            assert _wait_owner(session)
            assert _clipboard_text(session, "UTF8_STRING") == b"from the box"
            _set_owner(session, session.create_window(), session.intern_atom("CLIPBOARD"))
            p = self._boxed(xserver, env, "boxed paster", "--paste")
            assert _answer(session, b"into the box"), "the session owner was not asked"
            p.wait_for("pasted into the box")


class TestNamespacePerApp:
    """--sandbox-per-app: every sandboxed application gets a namespace of
    its own, and Wayland clients cannot pass data around X's rules"""

    xserver_args = TestSandbox.xserver_args
    _namespace_of = TestSandbox._namespace_of

    @contextlib.contextmanager
    def _wx11(self, xserver, tmp_path, *args):
        from test_xns_listen import _xauth_file
        build = Path(os.environ.get("XSERVER_BUILDDIR", Path(__file__).parents[2] / "build"))
        runtime = tempfile.mkdtemp(prefix="wx11-")
        env = dict(os.environ, DISPLAY=f":{xserver.display_num}", XDG_RUNTIME_DIR=runtime,
                   XAUTHORITY=_xauth_file(tmp_path / "xauth", xserver.display_num),
                   WX11_XNS_LISTEN=str(build / "utils" / "xns-listen" / "xns-listen"))
        env.pop("WAYLAND_DISPLAY", None)
        self.procs = [Proc([str(WX11), "--sandbox-per-app", *args], env)]
        try:
            line = self.procs[0].line()
            assert line and line.startswith("WAYLAND_DISPLAY="), (line, self.procs[0].stderr())
            env["WAYLAND_DISPLAY"] = line.split("=", 1)[1]
            yield env
        finally:
            for p in reversed(self.procs):
                p.stop()
            shutil.rmtree(runtime, ignore_errors=True)

    def _run(self, xserver, env, title, app, *args):
        """a client, in a sandbox as app unless app is None, focused"""
        from test_xns_listen import COOKIE_PROTO, ROOT_COOKIE
        box = ["--security-context", app] if app else []
        c = Proc([str(CLIENT), "--title", title, *box, *args], env)
        self.procs.append(c)
        c.wait_for("drawn 64 48")
        auth = (COOKIE_PROTO, ROOT_COOKIE)
        conn = RawX11Connection(xserver.display_num, auth=auth)
        win = _window_named(conn, title)
        assert win, self.procs[0].stderr()
        Input(xserver, auth).focus(win)
        return c, win

    def test_each_application_has_its_own(self, xserver, tmp_path):
        from test_xns_listen import _manager
        with self._wx11(xserver, tmp_path) as env:
            wins = [self._run(xserver, env, title, app)[1] for title, app in
                    [("a", "org.example.A"), ("b", "org.example.B"), ("a2", "org.example.A")]]
            manager, opcode = _manager(xserver)
            a, b, a2 = [self._namespace_of(manager, opcode, w) for w in wins]
            assert a[1] == "org.example.A" and b[1] == "org.example.B"
            assert "root" not in (a[0], b[0]) and a[0] != b[0] and a2 == a

    @pytest.mark.parametrize("source, target, grant, gets", [
        (None, "org.example.B", None, False),
        ("org.example.A", "org.example.B", None, False),
        ("org.example.A", None, None, False),
        ("org.example.A", "org.example.A", None, True),
        (None, "org.example.B", "clipboard.read", True),
    ], ids=["session-to-app", "app-to-app", "app-to-session", "same-app", "granted"])
    def test_wayland_paste_follows_the_namespaces(self, xserver, tmp_path,
                                                  source, target, grant, gets):
        args = ["--sandbox-grant", grant] if grant else []
        with self._wx11(xserver, tmp_path, *args) as env:
            copier, _ = self._run(xserver, env, "copier", source, "--copy", "the secret")
            copier.wait_for("copied")
            paster, _ = self._run(xserver, env, "paster", target, "--paste")
            paster.wait_for("keyboard enter")
            heard = paster.heard(2.0)
            assert ("pasted the secret" in heard) == gets, heard


def _answer_incr(conn, chunks, utf8, incr):
    """X owner side: answer the next SelectionRequest in INCR chunks. The
    atoms are interned beforehand: a round trip here would take the
    request, if it came first, for its reply."""
    from test_clipboard_grants import (PROPERTY_CHANGE_MASK, PROPERTY_DELETE,
                                       _next_data_request, _notify, _property_event,
                                       _put, _select)
    ev = _next_data_request(conn, timeout=5.0)
    assert ev is not None, "WX11 did not ask the X owner"
    _t, _w, requestor, sel, _target, prop = struct.unpack_from("<IIIIII", ev.data, 4)
    conn.send_request(_select(requestor, PROPERTY_CHANGE_MASK))
    conn.send_request(_put(requestor, prop, incr, struct.pack("<I", sum(map(len, chunks))), 32))
    conn.send_request(_notify(requestor, sel, prop))
    for chunk in chunks + [b""]:
        assert _property_event(conn, requestor, prop, PROPERTY_DELETE, timeout=5.0), \
            "WX11 did not take the chunk"
        conn.send_request(_put(requestor, prop, utf8, chunk))


def test_large_x_copy_pastes_in_wayland(xserver, client):
    """large X selections come in chunks (INCR)"""
    from test_clipboard_grants import _set_owner
    owner = RawX11Connection(xserver.display_num)
    utf8, incr = owner.intern_atom("UTF8_STRING"), owner.intern_atom("INCR")
    _set_owner(owner, owner.create_window(), owner.intern_atom("CLIPBOARD"))
    c, win = _shown(xserver, client, "big paster", "--paste")
    Input(xserver).focus(win)
    c.wait_for("keyboard enter")
    chunks = [b"a" * 20000, b"b" * 20000, b"c" * 20000]
    _answer_incr(owner, chunks, utf8, incr)
    c.wait_for("pasted " + b"".join(chunks).decode(), timeout=15)


# WX11 gives up on a clipboard transfer that makes no progress for this
# long (10 s by default)
SHORT_STALL = {"WX11_CLIPBOARD_STALL_MS": "500"}


def _pasted_late(c, timeout=15.0):
    """the length a --paste-late client read"""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        line = c.line(end - time.monotonic())
        if line and line.startswith("pasted-late "):
            return int(line.split()[1])
    raise AssertionError(f"no paste (stderr: {c.stderr()})")


@pytest.mark.parametrize("wx11_env", [SHORT_STALL])
@pytest.mark.parametrize("late", [100, 2500])
def test_paste_that_is_not_read(xserver, client, late):
    """A Wayland client that does not read a paste: WX11 writes what the
    pipe takes, and after the stall closes it, without blocking anything.
    One that reads within the stall gets all of it."""
    from test_clipboard_grants import _set_owner
    owner = RawX11Connection(xserver.display_num)
    utf8, incr = owner.intern_atom("UTF8_STRING"), owner.intern_atom("INCR")
    _set_owner(owner, owner.create_window(), owner.intern_atom("CLIPBOARD"))
    c, win = _shown(xserver, client, "late paster", "--paste", "--paste-late", str(late))
    Input(xserver).focus(win)
    c.wait_for("keyboard enter")
    chunks = [bytes([0x61 + i]) * 20000 for i in range(10)]     # more than a pipe holds
    _answer_incr(owner, chunks, utf8, incr)
    n = _pasted_late(c)
    if late < 500:
        assert n == 200000
    else:
        assert 0 < n < 200000, n


@pytest.mark.parametrize("wx11_env", [SHORT_STALL])
def test_copy_that_is_never_written(xserver, client):
    """A Wayland client that never writes what it copied: the X client's
    paste is refused after the stall instead of waiting for ever, and
    the next paste is asked again."""
    from test_clipboard_grants import SELECTION_NOTIFY, _event
    c, win = _shown(xserver, client, "stalled copier", "--copy", "never", "--copy-stall")
    Input(xserver).focus(win)
    c.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_owner(conn), "WX11 did not take CLIPBOARD"
    for _ in range(2):
        req = conn.create_window()
        clip, utf8 = conn.intern_atom("CLIPBOARD"), conn.intern_atom("UTF8_STRING")
        prop = conn.intern_atom("WX11_TEST")
        start = time.monotonic()
        conn.send_request(struct.pack("<BxHIIIII", 24, 6, req, clip, utf8, prop, 0))
        ev = _event(conn, SELECTION_NOTIFY, timeout=8.0)
        assert ev is not None, "the paste was never answered"
        assert struct.unpack_from("<I", ev.data, 20)[0] == 0, "not refused"
        assert time.monotonic() - start >= 0.4
        c.wait_for("send stalled")


def _selection_text(conn, selection, target_name="UTF8_STRING"):
    """paste selection (an atom name) as target_name from an X client"""
    from test_clipboard_grants import _received
    win = conn.create_window()
    sel, target = conn.intern_atom(selection), conn.intern_atom(target_name)
    prop = conn.intern_atom("WX11_TEST")
    conn.send_request(struct.pack("<BxHIIIII", 24, 6, win, sel, target, prop, 0))
    return _received(conn, win, prop)


def test_wayland_primary_selection_pastes_in_x(xserver, client):
    c, win = _shown(xserver, client, "selecting", "--primary", "--copy", "selected text")
    Input(xserver).focus(win)
    c.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    from test_clipboard_grants import _owner
    end = time.monotonic() + 5
    while not _owner(conn, 1) and time.monotonic() < end:       # PRIMARY is atom 1
        time.sleep(0.05)
    assert _selection_text(conn, "PRIMARY") == b"selected text"
    # the clipboard is another matter
    assert not _owner(conn, conn.intern_atom("CLIPBOARD"))


def test_x_primary_selection_pastes_in_wayland(xserver, client):
    from test_clipboard_grants import _answer, _set_owner
    owner = RawX11Connection(xserver.display_num)
    _set_owner(owner, owner.create_window(), 1)                 # PRIMARY
    c, win = _shown(xserver, client, "middle click", "--primary", "--paste")
    Input(xserver).focus(win)
    assert _answer(owner, b"from X primary"), "WX11 did not ask the PRIMARY owner"
    c.wait_for("pasted from X primary")


@pytest.mark.parametrize("slide", [True, False])
def test_menu_at_the_screen_edge(xserver, client, slide):
    """a 100-wide menu opened 60 px into a window 70 px from the right edge
    would end 90 px off screen: slid back if the client allows it"""
    args = ["--popup", "100x20+60+5", "--grab"] + (["--popup-slide"] if slide else [])
    c, host = _shown(xserver, client, "edge", *args)
    conn = RawX11Connection(xserver.display_num)
    screen_w, _ = _geometry(conn, conn.root_window)
    conn.send_request(struct.pack("<BxHIHxxii", X_CONFIGURE_WINDOW, 5, host,
                                  CW_X | CW_Y, screen_w - 70, 0))
    end = time.monotonic() + 5
    while _place(conn, host)[0] != screen_w - 70 and time.monotonic() < end:
        time.sleep(0.05)
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=screen_w - 65, y=5)
    inp.fake(BUTTON_PRESS, 1)
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("popup drawn")
    popup = _popup_window(conn, host)
    x, y, w, h = _place(conn, popup)
    assert (y, w, h) == (5, 100, 20)
    assert x == (screen_w - 100 if slide else screen_w - 10)


def test_buffer_too_large_for_x_is_not_shown(xserver, client):
    """X sizes are 16-bit: a 40000 px wide buffer gets no window (it used
    to be cut to 16 bits), and WX11 carries on"""
    big = client("--title", "too wide", "--size", "40000x2")
    big.wait_for("drawn 40000 2")
    c, _ = _shown(xserver, client, "normal")
    assert not _window_named(RawX11Connection(xserver.display_num), "too wide")


# clipboard types other than text

def _pattern(n):
    """what wx11-test-client --copy-bytes N copies"""
    return bytes(i * 7 % 251 for i in range(n))


def _get_property(conn, win, prop, delete=False):
    """(type, value) of a property, all of it"""
    from test_clipboard_grants import X_GET_PROPERTY
    seq = conn.send_request(struct.pack("<BBHIIIII", X_GET_PROPERTY, int(delete), 6,
                                        win, prop, 0, 0, 0x3FFFFFFF))
    r = _reply(conn, seq)
    ptype, _after, n = struct.unpack_from("<III", r.data, 8)
    fmt = r.data[1]
    return ptype, r.data[32:32 + n * max(fmt, 8) // 8]


def _convert_and_wait(conn, win, target):
    """ConvertSelection(CLIPBOARD, target) into WX11_TEST on win; the
    property it was answered in, or 0 for a refusal"""
    from test_clipboard_grants import SELECTION_NOTIFY, X_CONVERT_SELECTION, _event
    clip, prop = conn.intern_atom("CLIPBOARD"), conn.intern_atom("WX11_TEST")
    conn.send_request(struct.pack("<BxHIIIII", X_CONVERT_SELECTION, 6, win, clip, target,
                                  prop, 0))
    ev = _event(conn, SELECTION_NOTIFY, timeout=5.0)
    assert ev is not None, "no SelectionNotify"
    return struct.unpack_from("<I", ev.data, 20)[0]


def test_wayland_image_copy_pastes_in_x(xserver, client):
    """a Wayland client's image/png: offered in TARGETS (without text) and
    given in its own type"""
    c, win = _shown(xserver, client, "image copier", "--copy-bytes", "5000",
                    "--mime", "image/png")
    Input(xserver).focus(win)
    c.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_owner(conn), "WX11 did not take CLIPBOARD"
    png, utf8 = conn.intern_atom("image/png"), conn.intern_atom("UTF8_STRING")
    targets = conn.intern_atom("TARGETS")
    req = conn.create_window()
    prop = _convert_and_wait(conn, req, targets)
    assert prop
    _t, value = _get_property(conn, req, prop)
    offered = struct.unpack(f"<{len(value) // 4}I", value)
    assert png in offered and utf8 not in offered, offered
    prop = _convert_and_wait(conn, req, png)
    assert prop, "image/png refused"
    ptype, value = _get_property(conn, req, prop)
    assert ptype == png
    assert value == _pattern(5000)
    # text is not offered, so it is refused
    assert _convert_and_wait(conn, req, utf8) == 0


@pytest.mark.parametrize("wx11_env", [{"WX11_MAX_PROPERTY": "4096"}])
def test_large_wayland_copy_goes_in_chunks(xserver, client):
    """more than fits in one property goes by INCR: the size first, then a
    chunk each time the X client deletes the property, then an empty one"""
    from test_clipboard_grants import (PROPERTY_CHANGE_MASK, PROPERTY_DELETE,
                                       _property_event, _select)
    n = 50000
    c, win = _shown(xserver, client, "big image copier", "--copy-bytes", str(n),
                    "--mime", "image/png")
    Input(xserver).focus(win)
    c.wait_for("copied")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_owner(conn), "WX11 did not take CLIPBOARD"
    png, incr = conn.intern_atom("image/png"), conn.intern_atom("INCR")
    req = conn.create_window()
    conn.send_request(_select(req, PROPERTY_CHANGE_MASK))
    prop = _convert_and_wait(conn, req, png)
    assert prop
    ptype, value = _get_property(conn, req, prop, delete=True)
    assert ptype == incr
    assert struct.unpack("<I", value)[0] == n
    data, chunks = b"", 0
    while True:
        assert _property_event(conn, req, prop, 0, timeout=5.0), "no next chunk"  # NewValue
        ptype, chunk = _get_property(conn, req, prop, delete=True)
        assert ptype == png
        if not chunk:
            break
        assert len(chunk) <= 4096
        data += chunk
        chunks += 1
    assert chunks >= n // 4096
    assert data == _pattern(n)


def test_x_image_copy_pastes_in_wayland(xserver, client):
    """an X client's image/png (from its TARGETS) is offered to Wayland
    clients and pasted in that type"""
    from test_clipboard_grants import X_CHANGE_PROPERTY, _next_data_request, _notify, _pad
    owner = RawX11Connection(xserver.display_num)
    png = owner.intern_atom("image/png")
    owner_win = owner.create_window()
    from test_clipboard_grants import _set_owner
    _set_owner(owner, owner_win, owner.intern_atom("CLIPBOARD"))
    targets = owner.targets_atoms[0]
    c, win = _shown(xserver, client, "image paster", "--paste", "--mime", "image/png")
    Input(xserver).focus(win)
    c.wait_for("keyboard enter")
    ev = _next_data_request(owner, timeout=5.0, offer=[targets, png])
    assert ev is not None, "WX11 never asked for the image"
    c.wait_for("offer image/png")
    _t, _o, requestor, sel, target, prop = struct.unpack_from("<IIIIII", ev.data, 4)
    assert target == png
    data = _pattern(3000)
    body = _pad(data)
    owner.send_request(struct.pack("<BBHIIIBxxxI", X_CHANGE_PROPERTY, 0, 6 + len(body) // 4,
                                   requestor, prop, png, 8, len(data)) + body)
    owner.send_request(_notify(requestor, sel, prop))
    c.wait_for(f"pasted-bin 3000 {sum(data)}")


def _wait_pixel(conn, win, x, y, want, timeout=5.0):
    end = time.monotonic() + timeout
    while (got := _pixel(conn, win, x, y)) != want and time.monotonic() < end:
        time.sleep(0.05)
    return got


def test_subsurface_is_drawn_in_its_window(xserver, client):
    # a 20x10 green subsurface at 30,20 of a 64x48 red window (shown with
    # the parent's commit: synchronized)
    c, win = _shown(xserver, client, "video", "--subsurface", "20x10+30+20",
                    "--sub-color", "00ff00")
    conn = RawX11Connection(xserver.display_num)
    assert _geometry(conn, win) == (64, 48)         # the parent's size
    assert _wait_pixel(conn, win, 35, 25, 0x00ff00) == 0x00ff00
    assert _pixel(conn, win, 49, 29) == 0x00ff00    # its last pixel
    assert _pixel(conn, win, 50, 25) == 0xff0000    # just right of it
    assert _pixel(conn, win, 35, 30) == 0xff0000    # just below
    assert _pixel(conn, win, 5, 5) == 0xff0000


def test_subsurface_out_of_the_window_is_clipped(xserver, client):
    c, win = _shown(xserver, client, "clip", "--subsurface", "40x40+50+30",
                    "--sub-color", "0000ff")
    conn = RawX11Connection(xserver.display_num)
    assert _geometry(conn, win) == (64, 48)
    assert _wait_pixel(conn, win, 63, 47, 0x0000ff) == 0x0000ff
    assert _pixel(conn, win, 49, 29) == 0xff0000


def test_desynchronized_subsurface_updates_alone(xserver, client):
    c, win = _shown(xserver, client, "player", "--subsurface", "20x10+4+4",
                    "--sub-color", "00ff00", "--sub-desync", "--sub-recolor", "ffff00")
    c.wait_for("sub recolored")
    conn = RawX11Connection(xserver.display_num)
    assert _wait_pixel(conn, win, 10, 8, 0xffff00) == 0xffff00
    assert _pixel(conn, win, 40, 40) == 0xff0000    # the parent kept


def test_pointer_goes_to_the_subsurface_under_it(xserver, client):
    c, win = _shown(xserver, client, "hit", "--subsurface", "20x10+30+20")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=5, y=5)
    c.wait_for("pointer enter 5 5")
    inp.fake(MOTION_NOTIFY, x=35, y=25)             # into the subsurface
    c.wait_for("pointer enter sub 5 5")             # its own coordinates
    inp.fake(MOTION_NOTIFY, x=5, y=40)              # back out
    c.wait_for("pointer enter 5 40")


def test_subsurface_without_input_lets_the_pointer_through(xserver, client):
    c, win = _shown(xserver, client, "overlay", "--subsurface", "20x10+30+20",
                    "--sub-no-input")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=35, y=25)
    c.wait_for("pointer enter 35 25")               # the parent's
    assert not [line for line in c.heard() if "enter sub" in line]


# ---- drag and drop (XDND) ----

XDND_NAMES = ["XdndAware", "XdndEnter", "XdndPosition", "XdndStatus", "XdndLeave",
              "XdndDrop", "XdndFinished", "XdndSelection", "XdndActionCopy",
              "UTF8_STRING", "text/uri-list", "TARGETS"]


class XDragSource:
    """an X client dragging over a window, as XDND 5 has it"""

    def __init__(self, xserver):
        self.c = RawX11Connection(xserver.display_num)
        self.a = {n: self.c.intern_atom(n) for n in XDND_NAMES}
        self.c.targets_atoms = (self.a["TARGETS"], self.a["UTF8_STRING"])
        self.win = self.c.create_window()
        self.c.send_request(struct.pack("<BxHIII", 22, 4, self.win,       # SetSelectionOwner
                                        self.a["XdndSelection"], 0))

    def send(self, target, name, *data):
        data = (list(data) + [0] * 5)[:5]
        ev = struct.pack("<BBHII5I", CLIENT_MESSAGE, 32, 0, target, self.a[name], *data)
        self.c.send_request(struct.pack("<BBHII", X_SEND_EVENT, 0, 11, target, 0) + ev)

    def enter(self, target, *types):
        self.send(target, "XdndEnter", self.win, 5 << 24, *[self.a[t] for t in types])

    def position(self, target, x, y):
        self.send(target, "XdndPosition", self.win, 0, (x << 16) | y, 0, self.a["XdndActionCopy"])

    def message(self, name, timeout=5.0):
        """the next ClientMessage name sent to our window: its data"""
        end = time.monotonic() + timeout
        while (left := end - time.monotonic()) > 0:
            r = self.c.recv_response(timeout=left)
            if r is None:
                break
            if (r.response_type & 0x7F) == CLIENT_MESSAGE and \
                    struct.unpack_from("<I", r.data, 8)[0] == self.a[name]:
                return struct.unpack_from("<5I", r.data, 12)
        return None

    def accepted_status(self, target, x, y, timeout=5.0):
        """move to x, y until the target accepts (XdndStatus bit 0)"""
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.position(target, x, y)
            st = self.message("XdndStatus", timeout=0.5)
            if st and st[1] & 1:
                return st
        return None


def test_x_window_is_an_xdnd_target(xserver, client):
    _, win = _shown(xserver, client, "target")
    conn = RawX11Connection(xserver.display_num)
    assert _cardinal(conn, win, conn.intern_atom("XdndAware")) == 5


def test_x_drag_drops_in_wayland(xserver, client):
    from test_clipboard_grants import _answer
    c, win = _shown(xserver, client, "dropzone", "--drop")
    src = XDragSource(xserver)
    src.enter(win, "UTF8_STRING", "text/uri-list")
    st = src.accepted_status(win, 10, 10)
    c.wait_for("drag enter text/plain;charset=utf-8,UTF8_STRING,text/plain,TEXT,text/uri-list")
    assert st, "the Wayland client never accepted the drag"
    assert st[0] == win and st[4] == src.a["XdndActionCopy"]
    src.send(win, "XdndDrop", src.win)
    assert _answer(src.c, "dragged from X ✓".encode()), "WX11 did not ask for the drop"
    c.wait_for("dropped dragged from X ✓")
    fin = src.message("XdndFinished")
    assert fin and fin[0] == win and fin[1] & 1, fin


def test_x_drag_refused_by_wayland(xserver, client):
    # the client takes only PNG: never accepted, and the drop is refused
    c, win = _shown(xserver, client, "picky", "--drop", "--mime", "image/png")
    src = XDragSource(xserver)
    src.enter(win, "UTF8_STRING")
    src.position(win, 10, 10)
    c.wait_for("drag enter text/plain;charset=utf-8,UTF8_STRING,text/plain,TEXT")
    st = src.message("XdndStatus")
    assert st and not st[1] & 1, st
    src.send(win, "XdndDrop", src.win)
    fin = src.message("XdndFinished")
    assert fin and fin[0] == win and not fin[1] & 1, fin
    assert not any(line.startswith("dropped") for line in c.heard())


def test_x_drag_leaves_wayland(xserver, client):
    c, win = _shown(xserver, client, "passby", "--drop")
    src = XDragSource(xserver)
    src.enter(win, "UTF8_STRING")
    assert src.accepted_status(win, 10, 10)
    src.send(win, "XdndLeave", src.win)
    c.wait_for("drag leave")
    # a new drag afterwards works as the first
    src.enter(win, "UTF8_STRING")
    assert src.accepted_status(win, 12, 12), "no drag after a drag left"


X_MAP_WINDOW = 8
SELECTION_NOTIFY = 31


class XDropTarget:
    """an X client's window that takes XDND drops (version 5) of text"""

    def __init__(self, xserver, x, y, accept=True):
        from test_clipboard_grants import X_CHANGE_PROPERTY
        ATOM_ATOM = 4
        self.c = RawX11Connection(xserver.display_num)
        self.a = {n: self.c.intern_atom(n) for n in XDND_NAMES + [
            "XdndTypeList", "WX11_DROP", "text/plain;charset=utf-8", "STRING", "TEXT"]}
        self.accept = accept
        self.win = self.c.create_window(width=100, height=100, x=x, y=y)
        self.c.send_request(struct.pack("<BBHIIIBxxxII", X_CHANGE_PROPERTY, 0, 7, self.win,
                                        self.a["XdndAware"], ATOM_ATOM, 32, 1, 5))
        self.c.send_request(struct.pack("<BxHI", X_MAP_WINDOW, 2, self.win))
        self.heard = []         # the XDND messages, by name
        self.source = None
        self.dropped = None     # the text fetched on XdndDrop

    def send(self, to, name, *data):
        data = (list(data) + [0] * 5)[:5]
        ev = struct.pack("<BBHII5I", CLIENT_MESSAGE, 32, 0, to, self.a[name], *data)
        self.c.send_request(struct.pack("<BBHII", X_SEND_EVENT, 0, 11, to, 0) + ev)

    def run(self, until, timeout=5.0):
        """answer XDND messages until *until* (a message name) came"""
        names = {v: k for k, v in self.a.items()}
        end = time.monotonic() + timeout
        while (left := end - time.monotonic()) > 0:
            r = self.c.recv_response(timeout=left)
            if r is None:
                break
            code = r.response_type & 0x7F
            if code == SELECTION_NOTIFY:
                prop = struct.unpack_from("<I", r.data, 20)[0]
                if prop:
                    self.dropped = _get_property(self.c, self.win, prop, delete=True)[1]
                self.send(self.source, "XdndFinished", self.win, int(bool(prop)),
                          self.a["XdndActionCopy"] if prop else 0)
                continue
            if code != CLIENT_MESSAGE:
                continue
            msg = names.get(struct.unpack_from("<I", r.data, 8)[0])
            d = struct.unpack_from("<5I", r.data, 12)
            self.heard.append(msg)
            if msg == "XdndEnter":
                self.source = d[0]
                self.enter = d
            elif msg == "XdndPosition":
                self.send(self.source, "XdndStatus", self.win, int(self.accept) | 2, 0, 0,
                          self.a["XdndActionCopy"] if self.accept else 0)
            elif msg == "XdndDrop":
                # fetch the drop as UTF-8 text
                self.c.send_request(struct.pack("<BxHIIIII", 24, 6, self.win,   # ConvertSelection
                                                self.a["XdndSelection"], self.a["UTF8_STRING"],
                                                self.a["WX11_DROP"], d[2]))
            if msg == until:
                return d
        return None

    def types(self):
        """the types the source offers, all of them (XdndTypeList)"""
        _t, value = _get_property(self.c, self.source, self.a["XdndTypeList"])
        atoms = struct.unpack(f"<{len(value) // 4}I", value)
        names = {v: k for k, v in self.a.items()}
        return [names.get(a, a) for a in atoms]


def _drag_out(xserver, c, inp, to_x, to_y):
    """press on the Wayland window, then move over the screen to to_x, to_y"""
    inp.fake(MOTION_NOTIFY, x=10, y=10)
    c.wait_for("pointer enter 10 10")
    inp.fake(BUTTON_PRESS, 1)
    c.wait_for("drag started")
    inp.fake(MOTION_NOTIFY, x=20, y=20)
    inp.fake(MOTION_NOTIFY, x=to_x, y=to_y)


def _reach(target, inp, x, y):
    """the drag's XdndPosition at target: "drag started" is printed once
    the client sent it, so motion may reach WX11 before the drag does;
    move again until the drag arrives"""
    for i in range(10):
        if target.run("XdndPosition", timeout=0.5):
            return True
        inp.fake(MOTION_NOTIFY, x=x + i % 2, y=y)
    return False


def test_wayland_drag_drops_in_x(xserver, client):
    c, win = _shown(xserver, client, "dragging", "--drag", "dragged from Wayland ✓")
    target = XDropTarget(xserver, 200, 0)
    inp = Input(xserver)
    _drag_out(xserver, c, inp, 250, 50)
    assert _reach(target, inp, 250, 50), f"no XDND position over the X window: {target.heard}"
    assert target.enter[1] >> 24 == 5
    assert "UTF8_STRING" in target.types() and "text/plain;charset=utf-8" in target.types()
    c.wait_for("drag target text/plain;charset=utf-8")
    inp.fake(BUTTON_RELEASE, 1)
    assert target.run("XdndDrop"), f"not dropped: {target.heard}"
    # the target asks for the text and says it is done (run answers)
    c.wait_for("drag sent")
    target.run("XdndFinished", timeout=1.0)
    assert target.dropped == "dragged from Wayland ✓".encode()
    c.wait_for("drag dropped")
    c.wait_for("drag finished")
    assert "XdndLeave" not in target.heard


def test_wayland_drag_refused_by_x(xserver, client):
    c, win = _shown(xserver, client, "refused", "--drag", "not wanted")
    target = XDropTarget(xserver, 200, 0, accept=False)
    inp = Input(xserver)
    _drag_out(xserver, c, inp, 250, 50)
    assert _reach(target, inp, 250, 50), f"no XDND position: {target.heard}"
    time.sleep(0.2)                 # the refusal reaches WX11
    inp.fake(BUTTON_RELEASE, 1)
    c.wait_for("drag cancelled")
    assert target.run("XdndLeave"), f"no XdndLeave: {target.heard}"
    assert "XdndDrop" not in target.heard
    assert not any(line in ("drag sent", "drag finished") for line in c.heard())


def _move(xserver, win, x, y):
    conn = RawX11Connection(xserver.display_num)
    conn.send_request(struct.pack("<BxHIHxxii", X_CONFIGURE_WINDOW, 5, win, 0x3, x, y))
    _reply(conn, conn.send_request(struct.pack("<BxH", X_GET_INPUT_FOCUS, 1)))


def test_wayland_drag_passes_over_x(xserver, client):
    # from one Wayland window over an X window to another Wayland window:
    # XdndLeave, and the drop lands in the second Wayland client
    src, _ = _shown(xserver, client, "roundtrip", "--drag", "stays in Wayland")
    dst, dwin = _shown(xserver, client, "landing", "--drop")
    _move(xserver, dwin, 100, 200)
    target = XDropTarget(xserver, 200, 0)
    inp = Input(xserver)
    _drag_out(xserver, src, inp, 250, 50)
    assert _reach(target, inp, 250, 50), f"no XDND position: {target.heard}"
    inp.fake(MOTION_NOTIFY, x=120, y=220)
    assert target.run("XdndLeave"), f"no XdndLeave: {target.heard}"
    dst.wait_for("drag enter text/plain;charset=utf-8")
    inp.fake(MOTION_NOTIFY, x=125, y=222)
    time.sleep(0.2)                 # the landing client's accept reaches WX11
    inp.fake(BUTTON_RELEASE, 1)
    dst.wait_for("dropped stays in Wayland")
    src.wait_for("drag finished")
    assert "XdndDrop" not in target.heard


def test_no_dmabuf_without_dri3(xserver, client):
    # the test server has no glamor: no zwp_linux_dmabuf_v1, and the
    # client draws with shm (it never opens the card)
    c, win = _shown(xserver, client, "plain", "--dmabuf", "/nonexistent", "--color", "00ff00")
    c.wait_for("no dmabuf")
    assert _pixel(RawX11Connection(xserver.display_num), win, 5, 5) == 0x00ff00


def _render_node():
    """XPRISM_RENDER_NODE, or the first render node, and its card node"""
    import glob
    def nvidia(node):     # takes no linear buffers: TestDmabuf skips there
        driver = Path(f"/sys/class/drm/{os.path.basename(node)}/device/driver")
        return driver.exists() and driver.resolve().name == "nvidia"
    nodes = [os.environ["XPRISM_RENDER_NODE"]] if os.environ.get("XPRISM_RENDER_NODE") else \
        sorted(glob.glob("/dev/dri/renderD*"), key=lambda n: (nvidia(n), n))
    for node in nodes:
        cards = glob.glob(f"/sys/class/drm/{os.path.basename(node)}/device/drm/card*")
        if cards and os.access(node, os.R_OK | os.W_OK):
            card = "/dev/dri/" + os.path.basename(cards[0])
            if os.access(card, os.R_OK | os.W_OK):
                return node, card
    return None, None


RENDER_NODE, CARD = _render_node()


def _client_pixmaps(conn, xid):
    """how many pixmaps the X client owning xid has (X-Resource)"""
    ext = conn.query_extension("X-Resource")
    assert ext, "no X-Resource"
    r = _reply(conn, conn.send_request(struct.pack("<BBHI", ext.opcode, 2, 2, xid)))
    n = struct.unpack_from("<I", r.data, 8)[0]
    pixmap = conn.intern_atom("PIXMAP")
    for i in range(n):
        atom, count = struct.unpack_from("<II", r.data, 32 + 8 * i)
        if atom == pixmap:
            return count
    return 0


@pytest.mark.skipif(RENDER_NODE is None, reason="no render node with a card node")
class TestDmabuf:
    """Zero-copy: on an X server with glamor (DRI3, Present) on a GPU,
    a client's dma-bufs become pixmaps that PresentPixmap shows, and come
    back to it when the X server is done with them. The client's dma-bufs
    are DRM dumb buffers of the GPU's card node."""

    @pytest.fixture
    def xserver_args(self):
        return ["-glamor", "-dri", RENDER_NODE]

    def _shown(self, xserver, client, title, *args, linear=True):
        c, win = _shown(xserver, client, title, "--dmabuf", CARD, *args)
        if "no dmabuf" in c.pending:
            pytest.skip("the X server has no DRI3 1.2 and Present 1.2 on " + RENDER_NODE)
        # dumb buffers are linear: an X server without the linear modifier
        # (NVIDIA's) refuses them, and real clients there allocate with
        # GBM, which the test client does not
        if linear and f"dmabuf modifier {0xffffffffffffff:#x}" in c.pending:
            pytest.skip("the X server takes no linear buffers on " + RENDER_NODE)
        return c, win

    def test_dmabuf_is_presented(self, xserver, client):
        c, win = self._shown(xserver, client, "gpu", "--color", "00ff00")
        c.wait_for("dmabuf created")
        conn = RawX11Connection(xserver.display_num)
        assert _pixel(conn, win, 5, 5) == 0x00ff00
        assert _pixel(conn, win, 63, 47) == 0x00ff00
        # shown from the buffer's own pixmap, kept while the buffer lives
        assert _client_pixmaps(conn, win) >= 1
        c.wait_for("dmabuf released")

    def test_buffers_come_back_and_are_reused(self, xserver, client):
        # 8 frames from two buffers: each frame waits for a buffer that
        # PresentIdle gave back
        c, win = self._shown(xserver, client, "frames", "--frames", "8", "--color", "123456")
        heard = c.heard(0)
        for _ in range(20):
            if heard.count("drawn 64 48") >= 8:
                break
            heard += c.heard(0.5)
        assert heard.count("drawn 64 48") >= 8, heard
        assert heard.count("dmabuf created") == 2, heard
        conn = RawX11Connection(xserver.display_num)
        assert _pixel(conn, win, 10, 10) == 0x123456
        # one pixmap per buffer, not one per frame
        assert _client_pixmaps(conn, win) == 2

    def test_dmabuf_under_a_subsurface_is_read_back(self, xserver, client):
        c, win = self._shown(xserver, client, "under", "--color", "ff0000",
                             "--subsurface", "16x16+8+8", "--sub-color", "0000ff")
        conn = RawX11Connection(xserver.display_num)
        assert _pixel(conn, win, 2, 2) == 0xff0000
        assert _pixel(conn, win, 12, 12) == 0x0000ff
        c.wait_for("dmabuf released")

    def test_alpha_dmabuf_in_an_argb_window(self, xserver, client):
        c, win = self._shown(xserver, client, "glass", "--alpha", "--color", "80800000")
        conn = RawX11Connection(xserver.display_num)
        assert _depth(conn, win) == 32
        assert _argb(conn, win, 5, 5) == 0x80800000

    def test_bad_dmabuf_is_refused(self, xserver, client):
        c, win = self._shown(xserver, client, "bad", "--dmabuf-bad", "--color", "00ffff",
                             linear=False)
        c.wait_for("dmabuf failed")
        assert _pixel(RawX11Connection(xserver.display_num), win, 5, 5) == 0x00ffff


X_CHANGE_WINDOW_ATTRIBUTES = 2
X_GET_CURSOR_IMAGE = 4          # XFIXES
CW_EVENT_MASK = 1 << 11
SUBSTRUCTURE_REDIRECT, SUBSTRUCTURE_NOTIFY = 1 << 20, 1 << 19


def _as_window_manager(conn):
    """receive what applications ask a window manager for"""
    conn.send_request(struct.pack("<BxHIII", X_CHANGE_WINDOW_ATTRIBUTES, 4, conn.root_window,
                                  CW_EVENT_MASK, SUBSTRUCTURE_NOTIFY))
    _reply(conn, conn.send_request(struct.pack("<BxH", X_GET_INPUT_FOCUS, 1)))


def _wm_message(conn, want, timeout=10.0):
    """the window and data of the next ClientMessage of the atom want.

    Intern the atom before the action that sends the message: intern_atom
    takes the first response as its reply, so a message arriving before
    the reply would be swallowed as one."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        r = conn.recv_response(timeout=end - time.monotonic())
        if r is None:
            break
        if r.response_type & 0x7F == CLIENT_MESSAGE:
            win, atom = struct.unpack_from("<II", r.data, 4)
            if atom == want:
                return win, struct.unpack_from("<5I", r.data, 12)
    raise AssertionError(f"no ClientMessage of atom {want}")


@pytest.mark.parametrize("option, atoms", [
    ("--maximize", ["_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_MAXIMIZED_HORZ"]),
    ("--fullscreen", ["_NET_WM_STATE_FULLSCREEN"]),
])
def test_maximize_and_fullscreen_reach_the_window_manager(xserver, client, option, atoms):
    conn = RawX11Connection(xserver.display_num)
    _as_window_manager(conn)
    want = [conn.intern_atom(a) for a in atoms]
    net_wm_state = conn.intern_atom("_NET_WM_STATE")
    c = client("--title", "big", option)
    win, data = _wm_message(conn, net_wm_state)
    assert data[0] == 1 and list(data[1:1 + len(want)]) == want
    c.wait_for(option[2:] + "d" if option == "--maximize" else option[2:])
    assert win == _window_named(conn, "big")


def test_minimize_reaches_the_window_manager(xserver, client):
    conn = RawX11Connection(xserver.display_num)
    _as_window_manager(conn)
    change_state = conn.intern_atom("WM_CHANGE_STATE")
    client("--title", "small", "--minimize")
    win, data = _wm_message(conn, change_state)
    assert data[0] == 3 and win == _window_named(conn, "small")


def test_a_window_is_moved_by_its_own_titlebar(xserver, client):
    c, win = _shown(xserver, client, "drag me", "--move")
    conn = RawX11Connection(xserver.display_num)
    _as_window_manager(conn)
    moveresize = conn.intern_atom("_NET_WM_MOVERESIZE")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=10, y=10)
    c.wait_for("pointer enter 10 10")
    inp.fake(BUTTON_PRESS, 1)
    got, data = _wm_message(conn, moveresize)
    assert got == win and data[:4] == (10, 10, 8, 1)
    # the window manager takes the release, so the client sees its end now
    c.wait_for("button 0x110 released")
    inp.fake(BUTTON_RELEASE, 1)


def _resize(conn, win, w, h):
    conn.send_request(struct.pack("<BxHIHxxII", X_CONFIGURE_WINDOW, 5, win,
                                  CW_WIDTH | CW_HEIGHT, w, h))


def _wait_geometry(conn, win, want, timeout=5.0):
    end = time.monotonic() + timeout
    while _geometry(conn, win) != want and time.monotonic() < end:
        time.sleep(0.05)
    assert _geometry(conn, win) == want


def _numbers(conn, win, name, type_=0):
    data = _property(conn, win, conn.intern_atom(name), type_)
    return struct.unpack(f"<{len(data) // 4}I", data)


class TestShadow:
    """Clients that draw their own shadow: the window is the part of the
    surface that set_window_geometry says"""

    SHADOW = ("--alpha", "--shadow", "10,14,12,28", "--color", "ff00ff00")

    def _knows_shadows(self, xserver):
        """a window manager that knows _GTK_FRAME_EXTENTS"""
        conn = RawX11Connection(xserver.display_num)
        supported, atom = conn.intern_atom("_NET_SUPPORTED"), conn.intern_atom("ATOM")
        conn.send_request(struct.pack("<BBHIIIBxxxII", X_CHANGE_PROPERTY, 0, 7, conn.root_window,
                                      supported, atom, 32, 1,
                                      conn.intern_atom("_GTK_FRAME_EXTENTS")))
        conn.intern_atom("WM_NAME")     # a round trip
        return conn

    def test_is_cut_off_without_support(self, xserver, client):
        _c, win = _shown(xserver, client, "no shadow", *self.SHADOW)
        conn = RawX11Connection(xserver.display_num)
        assert _geometry(conn, win) == (64, 48)
        for x, y in [(0, 0), (63, 0), (0, 47), (63, 47)]:
            _wait_pixel(conn, win, x, y, 0x00ff00)
        assert _numbers(conn, win, "_GTK_FRAME_EXTENTS") == ()

    def test_window_manager_hears_of_it(self, xserver, client):
        conn = self._knows_shadows(xserver)
        _c, win = _shown(xserver, client, "shadow", *self.SHADOW)
        assert _geometry(conn, win) == (64 + 24, 48 + 40)
        assert _numbers(conn, win, "_GTK_FRAME_EXTENTS") == (10, 14, 12, 28)
        # its own shadow: its own title bar too
        assert _numbers(conn, win, "_MOTIF_WM_HINTS")[:3] == (2, 0, 0)
        _wait_pixel(conn, win, 10, 12, 0x00ff00)
        _wait_pixel(conn, win, 9, 11, 0x000000)

    @pytest.mark.parametrize("known, around", [(True, (24, 40)), (False, (0, 0))])
    def test_resizing_asks_for_the_window_in_it(self, xserver, client, known, around):
        """the client's sizes are without the shadow; the two must not
        chase each other"""
        conn = self._knows_shadows(xserver) if known else RawX11Connection(xserver.display_num)
        c, win = _shown(xserver, client, "resized shadow", *self.SHADOW)
        size = (200 + around[0], 150 + around[1])
        _resize(conn, win, *size)
        c.wait_for("configure 200 150")
        c.wait_for("drawn 200 150")
        assert not [line for line in c.heard(1.0) if line.startswith("configure")]
        assert _geometry(conn, win) == size

    def test_pointer_is_where_the_picture_is(self, xserver, client):
        c, _win = _shown(xserver, client, "cut pointer", *self.SHADOW)
        inp = Input(xserver)
        inp.fake(MOTION_NOTIFY, x=5, y=6)
        c.wait_for("pointer enter 15 18")   # the surface begins at -10,-12
        inp.fake(MOTION_NOTIFY, x=7, y=8)
        c.wait_for("motion 17 20")

    def test_clicks_go_through_it(self, xserver, client):
        self._knows_shadows(xserver)
        c, _win = _shown(xserver, client, "click through", *self.SHADOW)
        inp = Input(xserver)
        inp.fake(MOTION_NOTIFY, x=12, y=14)
        c.wait_for("pointer enter 12 14")
        inp.fake(MOTION_NOTIFY, x=3, y=3)
        c.wait_for("pointer leave")

    @pytest.mark.parametrize("known, at", [(True, (20, 17)), (False, (10, 5))])
    def test_menu_is_placed_from_the_window_in_it(self, xserver, client, known, at):
        if known:
            self._knows_shadows(xserver)
        c, host = _shown(xserver, client, "shadow menu", *self.SHADOW, "--popup", "30x20+10+5")
        c.wait_for("popup drawn")
        conn = RawX11Connection(xserver.display_num)
        popup = _popup_window(conn, host)
        assert popup
        assert _place(conn, popup) == (*at, 30, 20)


@pytest.mark.parametrize("who, hints", [("client", (2, 0, 0)), ("server", ())])
def test_who_draws_the_title_bar(xserver, client, who, hints):
    c, win = _shown(xserver, client, f"title by {who}", "--decoration", who)
    c.wait_for(f"decoration {who}")
    conn = RawX11Connection(xserver.display_num)
    assert _numbers(conn, win, "_MOTIF_WM_HINTS")[:3] == hints


def test_limits_of_the_size_reach_the_window_manager(xserver, client):
    _c, win = _shown(xserver, client, "limited", "--min", "50x40", "--max", "300x200")
    conn = RawX11Connection(xserver.display_num)
    hints = _numbers(conn, win, "WM_NORMAL_HINTS")
    min_and_max = 1 << 4 | 1 << 5           # PMinSize, PMaxSize
    assert hints[0] & min_and_max == min_and_max
    assert hints[5:9] == (50, 40, 300, 200)


def test_window_takes_the_size_the_client_keeps_to(xserver, client):
    """a terminal has whole characters only: no strip is left beside it"""
    c, win = _shown(xserver, client, "steps", "--step", "16")
    conn = RawX11Connection(xserver.display_num)
    _resize(conn, win, 125, 95)
    c.wait_for("configure 125 95")
    c.wait_for("drawn 112 80")
    _wait_geometry(conn, win, (112, 80))
    # and it is no dialogue of sizes without end
    assert not [line for line in c.heard(1.0) if line.startswith("configure")]


def test_pictures_of_older_sizes_do_not_undo_a_resize(xserver, client):
    """while an edge is dragged, each picture is of a size from a moment
    ago: the window keeps to what the window manager said last"""
    c, win = _shown(xserver, client, "dragged edge")
    conn = RawX11Connection(xserver.display_num)
    _as_window_manager(conn)
    sizes = [(100 + 7 * i, 90 + 5 * i) for i in range(60)]
    for size in sizes:
        _resize(conn, win, *size)
    c.wait_for(f"drawn {sizes[-1][0]} {sizes[-1][1]}")
    seen, end = [], time.monotonic() + 1.0
    while time.monotonic() < end:
        r = conn.recv_response(timeout=0.2)
        if r is not None and r.response_type & 0x7F == CONFIGURE_NOTIFY:
            seen.append(struct.unpack_from("<HH", r.data, 20))
    assert seen == sizes, "the window went back to an older size"


def test_the_focused_window_is_active(xserver, client):
    c, win = _shown(xserver, client, "active")
    assert "activated" not in c.heard()
    inp = Input(xserver)
    inp.focus(win)
    c.wait_for("activated")


def test_client_cursor_is_shown(xserver, client):
    c, _win = _shown(xserver, client, "pointed at", "--cursor", "00ff00")
    inp = Input(xserver)
    inp.fake(MOTION_NOTIFY, x=10, y=10)
    c.wait_for("cursor set")
    conn = RawX11Connection(xserver.display_num)
    ext = conn.query_extension("XFIXES")
    _reply(conn, conn.send_request(struct.pack("<BBHII", ext.opcode, 0, 3, 5, 0)))
    end = time.monotonic() + 5
    while True:
        r = _reply(conn, conn.send_request(struct.pack("<BBH", ext.opcode,
                                                       X_GET_CURSOR_IMAGE, 1)))
        size = struct.unpack_from("<HHHH", r.data, 12)     # w, h, hot x, hot y
        if size == (8, 8, 2, 3) or time.monotonic() > end:
            break
        time.sleep(0.05)
    assert size == (8, 8, 2, 3)
    assert struct.unpack_from("<I", r.data, 32)[0] & 0xFFFFFF == 0x00ff00


class TestPointerLock:
    """zwp_pointer_constraints_v1 and zwp_relative_pointer_v1 (games)"""

    def _start(self, xserver, client, *args):
        c, win = _shown(xserver, client, "a game", *args)
        inp = Input(xserver)
        inp.focus(win)
        c.wait_for("keyboard enter")
        inp.fake(MOTION_NOTIFY, x=30, y=20)
        c.wait_for("pointer enter 30 20")
        return c, win, inp

    def _pointer(self, inp):
        r = _reply(inp.c, inp.c.send_request(struct.pack("<BxHI", 38, 2, inp.c.root_window)))
        return struct.unpack_from("<hh", r.data, 16)

    def _wait_pointer(self, inp, want):
        end = time.monotonic() + 5
        while (at := self._pointer(inp)) != want and time.monotonic() < end:
            time.sleep(0.02)
        assert at == want

    def _move(self, inp, dx, dy):
        inp.fake(MOTION_NOTIFY, 1, dx, dy)      # relative

    def test_locked_pointer_stays_and_reports_motion(self, xserver, client):
        c, _win, inp = self._start(xserver, client, "--lock")
        c.wait_for("locked")
        c.heard(0.2)            # (motion from before the lock)
        # further than the window and the screen go
        for _ in range(20):
            self._move(inp, 100, -70)
        for _ in range(20):
            c.wait_for("relative 100 -70 100 -70")
        self._wait_pointer(inp, (30, 20))
        # buttons and the wheel still go to the game, and nothing else did
        inp.fake(BUTTON_PRESS, 1)
        inp.fake(BUTTON_RELEASE, 1)
        c.wait_for("button 0x110 pressed")
        c.wait_for("button 0x110 released")
        inp.fake(BUTTON_PRESS, 5)
        inp.fake(BUTTON_RELEASE, 5)
        c.wait_for("axis vertical 15")
        assert not [line for line in c.heard() if line.startswith(("motion", "pointer"))]

    def test_motion_goes_to_nobody_else(self, xserver, client):
        c, _win, inp = self._start(xserver, client, "--lock")
        c.wait_for("locked")
        # an X client wants all the pointer's motion on the root window
        spy = RawX11Connection(xserver.display_num)
        spy.send_request(struct.pack("<BBHIII", 2, 0, 4, spy.root_window, 1 << 11, 1 << 6))
        _pixel(spy, spy.root_window, 0, 0)
        self._move(inp, 5, 5)
        c.wait_for("relative 5 5 5 5")
        assert spy.recv_response(timeout=0.5) is None

    def test_destroying_the_lock_frees_the_pointer_at_the_hint(self, xserver, client):
        c, _win, inp = self._start(xserver, client, "--lock", "--hint", "7,9")
        c.wait_for("locked")
        self._move(inp, 5, 5)
        c.wait_for("relative 5 5 5 5")
        inp.key(X_KEY_A)
        self._wait_pointer(inp, (7, 9))
        self._move(inp, 3, 4)
        c.wait_for("motion 10 13")
        self._wait_pointer(inp, (10, 13))

    def test_lock_ends_with_the_focus_and_comes_back(self, xserver, client):
        c, win, inp = self._start(xserver, client, "--lock")
        c.wait_for("locked")
        inp.focus(inp.c.root_window)
        c.wait_for("unlocked")
        self._move(inp, 10, 10)
        self._wait_pointer(inp, (40, 30))
        inp.focus(win)
        c.wait_for("locked")
        self._move(inp, 10, 10)
        c.wait_for("relative 10 10 10 10")
        self._wait_pointer(inp, (40, 30))

    def test_oneshot_lock_does_not_come_back(self, xserver, client):
        c, win, inp = self._start(xserver, client, "--lock", "--oneshot")
        c.wait_for("locked")
        inp.focus(inp.c.root_window)
        c.wait_for("unlocked")
        inp.focus(win)
        c.wait_for("keyboard enter")
        self._move(inp, 5, 5)
        self._wait_pointer(inp, (35, 25))
        assert "locked" not in c.heard()

    def test_no_lock_without_the_keyboard(self, xserver, client):
        c, _win = _shown(xserver, client, "in the background", "--lock")
        inp = Input(xserver)
        inp.focus(inp.c.root_window)
        inp.fake(MOTION_NOTIFY, x=30, y=20)
        c.wait_for("pointer enter 30 20")
        self._move(inp, 5, 5)
        c.wait_for("motion 35 25")
        assert "locked" not in c.heard()

    def test_the_pointer_is_free_after_the_game_is_gone(self, xserver, client):
        c, _win, inp = self._start(xserver, client, "--lock")
        c.wait_for("locked")
        c.p.kill()
        end = time.monotonic() + 5
        while self._pointer(inp) == (30, 20) and time.monotonic() < end:
            self._move(inp, 5, 5)
            time.sleep(0.05)
        assert self._pointer(inp) != (30, 20)

    def test_confined_pointer_stays_in_the_window(self, xserver, client):
        c, _win, inp = self._start(xserver, client, "--confine")
        c.wait_for("confined")
        self._move(inp, 10, 5)
        c.wait_for("motion 40 25")
        c.wait_for("relative 10 5 10 5")
        self._move(inp, 500, 500)
        self._wait_pointer(inp, (63, 47))       # its last pixel
        inp.key(X_KEY_A)
        # free once WX11 has heard that the client gave it up
        end = time.monotonic() + 5
        while self._pointer(inp) == (63, 47) and time.monotonic() < end:
            self._move(inp, 10, 10)
            time.sleep(0.05)
        x, y = self._pointer(inp)
        assert x > 63 and y > 47


class TestIdleInhibit:
    """zwp_idle_inhibit_manager_v1 (video players)"""

    def _saver(self, conn):
        op = conn.query_extension("MIT-SCREEN-SAVER").opcode
        r = _reply(conn, conn.send_request(struct.pack("<BBHI", op, 1, 2, conn.root_window)))
        return r.data[1]                        # 0: off, 1: on

    def _wait_on(self, conn, timeout):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self._saver(conn) == 1:
                return True
            time.sleep(0.1)
        return False

    @pytest.mark.parametrize("how", ["destroyed", "client gone"])
    def test_holds_off_the_screen_saver(self, xserver, client, how):
        conn = RawX11Connection(xserver.display_num)
        c, win = _shown(xserver, client, "a film", "--idle-inhibit")
        inp = Input(xserver)
        inp.focus(win)
        c.wait_for("inhibiting")
        conn.send_request(struct.pack("<BxHhhBBxx", 107, 3, 1, 0, 1, 1))    # SetScreenSaver: 1 s
        assert not self._wait_on(conn, 2.5)
        if how == "destroyed":
            inp.key(X_KEY_A)
        else:
            c.p.kill()
        assert self._wait_on(conn, 5), "the screen saver does not come back"


class TestScale:
    """wp_fractional_scale_v1, wp_viewporter and wl_output.scale: Wayland
    clients have their own units, X has pixels"""

    @pytest.fixture
    def xserver_dpi(self, xserver):
        conn = RawX11Connection(xserver.display_num)    # kept: no server reset
        return lambda dpi: _set_dpi(conn, dpi)

    @pytest.fixture
    def scaled(self, xserver, xserver_dpi, request):
        """wx11 started on a desktop of 144 dpi: 1.5"""
        xserver_dpi(144)
        return request.getfixturevalue("client")

    def _start(self, xserver, client, title, *args):
        c, win = _shown(xserver, client, title, *args)
        return c, win, RawX11Connection(xserver.display_num)

    def test_nothing_changes_without_a_dpi(self, xserver, client):
        c, win, conn = self._start(xserver, client, "plain", "--fractional")
        c.wait_for("output scale 1")
        c.wait_for("scale 120")
        assert _geometry(conn, win) == (64, 48)

    def test_client_draws_the_windows_pixels(self, xserver, scaled):
        c = scaled("--title", "sharp", "--fractional", "--checker")
        c.wait_for("output scale 2")        # rounded up, for the others
        c.wait_for("scale 180")
        c.wait_for("drawn 64 48")
        conn = RawX11Connection(xserver.display_num)
        win = _window_named(conn, "sharp")
        assert _geometry(conn, win) == (96, 72)
        # every pixel as the client drew it, not a resampled blend
        _wait_pixel(conn, win, 94, 70, 0xff0000)
        for x, y in [(0, 0), (1, 0), (0, 1), (47, 33), (94, 71), (95, 71)]:
            want = 0 if (x + y) % 2 else 0xff0000
            assert _pixel(conn, win, x, y) == want, (x, y)

    @pytest.mark.parametrize("buffer_scale", [1, 2, 3])
    def test_other_clients_are_resampled(self, xserver, scaled, buffer_scale):
        c, win, conn = self._start(xserver, scaled, "old", "--buffer-scale", str(buffer_scale))
        assert _geometry(conn, win) == (96, 72)
        assert _wait_pixel(conn, win, 95, 71, 0xff0000) == 0xff0000
        assert _pixel(conn, win, 0, 0) == 0xff0000

    @pytest.mark.parametrize("w,h", [(150, 120), (151, 121), (152, 122), (100, 101)])
    @pytest.mark.parametrize("how", [["--fractional"], ["--buffer-scale", "2"]])
    def test_window_keeps_the_size_the_wm_gave_it(self, xserver, scaled, w, h, how):
        c, win, conn = self._start(xserver, scaled, "odd", *how)
        _resize(conn, win, w, h)
        lw, lh = -(-w * 2 // 3), -(-h * 2 // 3)         # covers the window
        c.wait_for(f"configure {lw} {lh}")
        c.wait_for(f"drawn {lw} {lh}")
        assert _wait_pixel(conn, win, w - 1, h - 1, 0xff0000) == 0xff0000
        assert _geometry(conn, win) == (w, h)
        assert not [line for line in c.heard(0.3) if line.startswith("configure")]

    def test_one_pixel_more_is_no_new_size_for_the_client(self, xserver, scaled):
        c, win, conn = self._start(xserver, scaled, "nudge", "--fractional")
        _resize(conn, win, 151, 120)                    # 100.7 x 80
        c.wait_for("drawn 101 80")
        _wait_pixel(conn, win, 150, 119, 0xff0000)
        _resize(conn, win, 149, 119)                    # 99.3 x 79.3
        c.wait_for("drawn 100 80")
        assert _wait_pixel(conn, win, 148, 118, 0xff0000) == 0xff0000
        c.heard(0.3)
        _resize(conn, win, 150, 120)                    # 100 x 80: the same
        assert _wait_pixel(conn, win, 149, 119, 0xff0000) == 0xff0000
        assert not [line for line in c.heard(0.3) if line.startswith("configure")]
        assert _geometry(conn, win) == (150, 120)

    def test_pointer_is_in_the_clients_units(self, xserver, scaled):
        c, _win, _conn = self._start(xserver, scaled, "point", "--fractional",
                                     "--subsurface", "20x10+30+20")
        inp = Input(xserver)
        inp.fake(MOTION_NOTIFY, x=15, y=30)
        c.wait_for("pointer enter 10 20")
        inp.fake(MOTION_NOTIFY, x=48, y=33)             # 32, 22
        c.wait_for("pointer enter sub 2 2")
        inp.fake(MOTION_NOTIFY, x=93, y=69)             # beyond 64 x 48 pixels
        c.wait_for("pointer enter 62 46")

    def test_subsurface_place(self, xserver, scaled):
        _c, win, conn = self._start(xserver, scaled, "sub", "--fractional", "--subsurface",
                                    "20x10+30+20", "--sub-color", "00ff00")
        assert _geometry(conn, win) == (96, 72)
        assert _wait_pixel(conn, win, 45, 30, 0x00ff00) == 0x00ff00
        assert _pixel(conn, win, 74, 44) == 0x00ff00    # its last pixel
        for x, y in [(44, 30), (45, 29), (75, 44), (74, 45)]:
            assert _pixel(conn, win, x, y) == 0xff0000, (x, y)

    def test_popup_place(self, xserver, scaled):
        c, host, conn = self._start(xserver, scaled, "menu", "--fractional", "--popup", "30x20+10+6",
                                    "--popup-color", "00ffff")
        c.wait_for("popup configure 10 6 30 20")
        c.wait_for("popup drawn")
        popup = _popup_window(conn, host)
        assert _place(conn, popup) == (15, 9, 45, 30)
        assert _wait_pixel(conn, popup, 44, 29, 0x00ffff) == 0x00ffff

    def test_popup_slides_at_the_screens_edge(self, xserver, scaled):
        c, host, conn = self._start(xserver, scaled, "edge")
        c.stop()
        sw, sh = _geometry(conn, conn.root_window)
        at = f"30x20+{int(sw / 1.5) - 10}+6"
        c, host, conn = self._start(xserver, scaled, "edge 2", "--popup", at, "--popup-slide")
        c.wait_for("popup drawn")
        x, _y, w, _h = _place(conn, _popup_window(conn, host))
        assert w == 45 and sw - 2 <= x + w <= sw

    def test_locked_pointer(self, xserver, scaled):
        c, win, _conn = self._start(xserver, scaled, "game", "--fractional", "--lock", "--hint", "20,10")
        inp = Input(xserver)
        inp.focus(win)
        c.wait_for("keyboard enter")
        inp.fake(MOTION_NOTIFY, x=90, y=60)
        c.wait_for("locked")
        inp.fake(MOTION_NOTIFY, 1, 30, -15)
        c.wait_for("relative 20 -10 30 -15")
        inp.key(X_KEY_A)
        TestPointerLock()._wait_pointer(inp, (30, 15))

    def test_desktop_changes_its_scale(self, xserver, client, xserver_dpi):
        c, win, conn = self._start(xserver, client, "live", "--fractional")
        c.wait_for("scale 120")
        _resize(conn, win, 120, 90)
        c.wait_for("drawn 120 90")
        xserver_dpi(192)
        c.wait_for("output scale 2")
        c.wait_for("configure 60 45")       # as many pixels as before
        c.wait_for("drawn 60 45")
        assert _geometry(conn, win) == (120, 90)
        xserver_dpi(None)
        c.wait_for("drawn 120 90")
        assert _geometry(conn, win) == (120, 90)


def _set_dpi(conn, dpi):
    text = b"" if dpi is None else b"*foo:\tbar\nXft.dpi:\t%d\nXft.hinting:\t1\n" % dpi
    body = text + b"\0" * (-len(text) % 4)
    conn.send_request(struct.pack("<BBHIIIBxxxI", 18, 0, 6 + len(body) // 4, conn.root_window,
                                  23, 31, 8, len(text)) + body)     # RESOURCE_MANAGER, STRING
    _geometry(conn, conn.root_window)       # done


def _resize(conn, win, w, h):
    conn.send_request(struct.pack("<BxHIHxxII", X_CONFIGURE_WINDOW, 5, win,
                                  CW_WIDTH | CW_HEIGHT, w, h))


class TestInputMethod:
    """zwp_text_input_v3: Wayland clients use the X input method (XIM)"""

    N, I, RETURN = 57, 31, 36

    def _start(self, xserver, client, *args, title="writing"):
        c, win = _shown(xserver, client, title, "--text", "10,12,2,16", *args)
        inp = Input(xserver)
        inp.focus(win)
        c.wait_for("keyboard enter")
        return c, win, inp

    @pytest.fixture
    def im(self, xserver):
        with XimServer(xserver.display_num) as server:
            yield server

    def test_text_is_composed(self, xserver, im, client):
        c, win, inp = self._start(xserver, client)
        c.wait_for("text enter")
        im.wait_for("focus")
        inp.key(self.N)
        c.wait_for("preedit 1 n")
        inp.key(self.I)
        c.wait_for("preedit 2 ni")
        c.heard(0.2)
        im.pause = 0.2
        inp.key(SPACE)
        assert c.heard(0.5) == ["commit 中文", "preedit none"]
        # (the client saw none of those keys, and no state in between)
        inp.key(self.RETURN)                # not for the input method
        c.wait_for("key 28 pressed")
        c.wait_for("key 28 released")

    def test_context(self, xserver, im, client):
        c, win, inp = self._start(xserver, client)
        ic, values = im.wait_for("create")
        assert struct.unpack("<I", values["inputStyle"])[0] == 0x402
        assert struct.unpack("<I", values["clientWindow"])[0] == win
        assert im.wait_for("focus") == ic
        assert im.wait_for("spot") == (10, 28)          # below the cursor
        c.stop()

    def test_long_text(self, xserver, im, client):
        im.text = b"0123456789" * 900
        c, win, inp = self._start(xserver, client)
        im.wait_for("focus")
        inp.key(self.N)
        inp.key(SPACE)
        text = ""
        while len(text) < 9000:
            got = [line[7:] for line in c.heard(1.0) if line.startswith("commit ")]
            assert got, len(text)
            assert all(len(t) <= 4000 for t in got)     # a Wayland message has 4096 bytes
            text += "".join(got)
        assert text == "0123456789" * 900

    def test_other_style(self, xserver, client):
        """an input method that shows what is composed itself"""
        with XimServer(xserver.display_num, styles=(0x408, OVER_THE_SPOT)) as im:
            c, win, inp = self._start(xserver, client)
            _ic, values = im.wait_for("create")
            assert struct.unpack("<I", values["inputStyle"])[0] == OVER_THE_SPOT
            im.wait_for("focus")
            inp.key(self.N)
            inp.key(SPACE)
            c.wait_for("commit 中文")
            assert not [line for line in c.heard(0.2) if "preedit" in line]

    def test_passwords_are_not_for_it(self, xserver, im, client):
        c, win, inp = self._start(xserver, client, "--password")
        c.wait_for("text enter")
        c.heard(0.3)
        inp.key(self.N)
        c.wait_for("key 49 pressed")
        assert not [w for w, _ in im.heard if w == "key"]

    def test_client_without_text_input(self, xserver, im, client):
        c, win = _shown(xserver, client, "a game")
        inp = Input(xserver)
        inp.focus(win)
        inp.key(self.N)
        c.wait_for("key 49 pressed")
        assert not im.heard

    def test_focus_moves(self, xserver, im, client):
        a, wa, inp = self._start(xserver, client)
        one = im.wait_for("focus")
        inp.key(self.N)
        a.wait_for("preedit 1 n")
        b, wb, inp = self._start(xserver, client, title="two")
        a.wait_for("text leave")
        # what was being composed is given up
        assert im.wait_for("reset") == one
        assert im.wait_for("unfocus") == one
        b.wait_for("text enter")
        assert im.wait_for("focus") != one
        inp.key(self.I)
        b.wait_for("preedit 1 i")
        assert not [line for line in a.heard(0.2) if line.startswith(("preedit", "commit"))]
        inp.focus(wa)                       # the same context as before
        a.wait_for("text enter")
        assert im.wait_for("focus") == one

    def test_key_released_before_it_comes_back(self, xserver, client):
        """else it would repeat for ever; this input method hears nothing of
        keys being released"""
        with XimServer(xserver.display_num, forward=PRESS_MASK) as im:
            c, win, inp = self._start(xserver, client)
            im.wait_for("focus")
            im.hold = []
            inp.key(self.RETURN)
            im.wait_for("key")
            assert not [line for line in c.heard(0.3) if line.startswith("key ")]
            im.give_back()
            c.wait_for("key 28 pressed")
            c.wait_for("key 28 released")
            inp.fake(KEY_PRESS, self.RETURN)    # and the usual way
            c.wait_for("key 28 pressed")
            assert "key 28 released" not in c.heard(0.3)
            inp.fake(KEY_RELEASE, self.RETURN)
            c.wait_for("key 28 released")

    def test_input_method_ends(self, xserver, client):
        with XimServer(xserver.display_num) as im:
            c, win, inp = self._start(xserver, client)
            im.wait_for("focus")
            inp.key(self.N)
            c.wait_for("preedit 1 n")
        c.wait_for("text leave")
        inp.key(self.I)
        c.wait_for("key 23 pressed")
        assert "key 49 pressed" not in c.pending        # that one was used
        with XimServer(xserver.display_num) as im:      # it is restarted
            c.wait_for("text enter")
            im.wait_for("focus")
            inp.key(self.N)
            c.wait_for("preedit 1 n")

    def test_input_method_hangs(self, xserver, client):
        both = PRESS_MASK | RELEASE_MASK
        with XimServer(xserver.display_num, sync=both) as im:
            c, win, inp = self._start(xserver, client)
            im.wait_for("focus")
            inp.key(self.RETURN)
            c.wait_for("key 28 released")
            im.answer = False
            inp.key(self.RETURN)
            im.wait_for("key")
            c.heard(0.2)
            c.wait_for("key 28 pressed", timeout=10)    # the client gets it after all
            c.wait_for("key 28 released")
            inp.key(self.I)
            c.wait_for("key 23 pressed", timeout=1)

    @pytest.mark.parametrize("wx11_env", [{"XMODIFIERS": "@im=two"}, {"XMODIFIERS": "@im=none"}],
                             ids=["named", "none"])
    def test_xmodifiers(self, xserver, wx11_env, client):
        with XimServer(xserver.display_num, name="one") as one, \
                XimServer(xserver.display_num, name="two") as two:
            c, win, inp = self._start(xserver, client)
            if wx11_env["XMODIFIERS"] == "@im=two":
                two.wait_for("focus")
            else:
                inp.key(self.N)
                c.wait_for("key 49 pressed")
                assert not two.clients
            assert not one.clients

    def test_scaled(self, xserver, im, client):
        c, win, inp = self._start(xserver, client, "--fractional")
        im.wait_for("focus")
        conn = RawX11Connection(xserver.display_num)
        _set_dpi(conn, 144)
        im.heard.clear()
        c.wait_for("scale 180")
        assert im.wait_for("spot") == (15, 42)


class RawWayland:
    """a Wayland client that sends what a library would not (test/fuzz/wlfuzz.py)"""

    def __init__(self, env):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(5)
        self.sock.connect(os.path.join(env["XDG_RUNTIME_DIR"], env["WAYLAND_DISPLAY"]))
        self.last, self.buffer = 2, b""
        self.send(1, 1, 2)                                          # wl_display.get_registry
        self.globals = {}
        for obj, opcode, body in self.sync():
            if (obj, opcode) == (2, 0):
                name, n = struct.unpack_from("=II", body)
                self.globals[body[8:7 + n].decode()] = name

    def new(self):
        self.last += 1
        return self.last

    def send(self, obj, opcode, *args, fds=()):
        """args: numbers (signed or not) and strings"""
        body = b""
        for a in args:
            if isinstance(a, str):
                a = a.encode() + b"\0"
                body += struct.pack("=I", len(a)) + a + b"\0" * (-len(a) % 4)
            else:
                body += struct.pack("=I", a & 0xFFFFFFFF)
        # after an error wx11 closes the connection, maybe before this is
        # sent: sync() still reads the error then (or finds there is none)
        with contextlib.suppress(BrokenPipeError, ConnectionResetError):
            socket.send_fds(self.sock, [struct.pack("=IHH", obj, opcode, 8 + len(body)) + body], fds)

    def bind(self, interface, version=1):
        i = self.new()
        self.send(2, 0, self.globals[interface], interface, version, i)
        return i

    def sync(self):
        """the events up to now; an error ends it with a wl_display.error"""
        cb, events = self.new(), []
        self.send(1, 0, cb)
        while not events or (events[-1][0] != cb and events[-1][:2] != (1, 0)):
            while len(self.buffer) < 8 or len(self.buffer) < (size := self.buffer[6] | self.buffer[7] << 8):
                data = self.sock.recv(65536)
                assert data, "wx11 closed the connection without an error"
                self.buffer += data
            obj, opcode = struct.unpack_from("=IH", self.buffer)
            events.append((obj, opcode, self.buffer[8:size]))
            self.buffer = self.buffer[size:]
        return events

    def error(self):
        """(object, code) of the protocol error, or None"""
        obj, opcode, body = self.sync()[-1]
        return struct.unpack_from("=II", body) if (obj, opcode) == (1, 0) else None


def test_a_focused_client_with_an_error_is_hung_up_on(xserver, wx11):
    """After a protocol error comes the end of the connection, also for the
    client with the focus, which WX11 still remembers. Left open, a client
    that waits for an answer would wait forever."""
    raw = RawWayland(wx11)
    compositor, wm, shm = raw.bind("wl_compositor"), raw.bind("xdg_wm_base"), raw.bind("wl_shm")
    surface, xdg, top = raw.new(), raw.new(), raw.new()
    raw.send(compositor, 0, surface)
    raw.send(wm, 2, xdg, surface)
    raw.send(xdg, 1, top)
    raw.send(top, 2, "focused")
    raw.send(surface, 6)
    for obj, opcode, body in raw.sync():
        if (obj, opcode) == (xdg, 0):
            raw.send(xdg, 4, struct.unpack("=I", body)[0])          # ack_configure
    pool, buffer = raw.new(), raw.new()
    with tempfile.TemporaryFile() as f:
        f.truncate(50 * 50 * 4)
        raw.send(shm, 0, pool, 50 * 50 * 4, fds=[f.fileno()])
    raw.send(pool, 0, buffer, 0, 50, 50, 50 * 4, 1)
    raw.send(surface, 1, buffer, 0, 0)
    raw.send(surface, 6)
    assert raw.error() is None
    conn = RawX11Connection(xserver.display_num)
    win = _window_named(conn, "focused")
    assert win
    Input(xserver).focus(win)
    time.sleep(0.3)
    assert raw.error() is None
    raw.send(surface, 99)                                           # no such request
    with contextlib.suppress(ConnectionResetError):
        while raw.sock.recv(65536):                                 # a timeout fails the test
            pass


def _dumb_buffer(w, h):
    """a DRM dumb buffer of CARD: its dma-buf and stride"""
    card = os.open(CARD, os.O_RDWR | os.O_CLOEXEC)
    try:
        # struct drm_mode_create_dumb; DRM_IOCTL_MODE_CREATE_DUMB
        dumb = bytearray(struct.pack("=IIIIIIQ", h, w, 32, 0, 0, 0, 0))
        fcntl.ioctl(card, 0xC02064B2, dumb)
        handle, stride = struct.unpack_from("=II", dumb, 16)
        # struct drm_prime_handle; DRM_IOCTL_PRIME_HANDLE_TO_FD
        prime = bytearray(struct.pack("=IIi", handle, os.O_CLOEXEC | os.O_RDWR, -1))
        fcntl.ioctl(card, 0xC00C642D, prime)
        return struct.unpack_from("=i", prime, 8)[0], stride
    finally:
        os.close(card)


@pytest.mark.skipif(RENDER_NODE is None, reason="no render node with a card node")
class TestDmabufCommits:
    """What the test client does not do with dma-bufs."""

    XR24, AR24 = 0x34325258, 0x34325241

    @pytest.fixture
    def xserver_args(self):
        return ["-glamor", "-dri", RENDER_NODE]

    def _buffer(self, raw, w, h, fourcc):
        if "zwp_linux_dmabuf_v1" not in raw.globals:
            pytest.skip("the X server has no DRI3 1.2 and Present 1.2 on " + RENDER_NODE)
        dmabuf, params, buffer = raw.bind("zwp_linux_dmabuf_v1", 3), raw.new(), raw.new()
        fd, stride = _dumb_buffer(w, h)
        raw.send(dmabuf, 1, params)
        raw.send(params, 1, 0, 0, stride, 0, 0, fds=[fd])           # add: linear
        os.close(fd)
        raw.send(params, 3, buffer, w, h, fourcc, 0)                # create_immed
        if raw.error():
            pytest.skip("the X server takes no linear buffers on " + RENDER_NODE)
        return buffer

    def _shm_buffer(self, raw, w, h):
        shm, pool, buffer = raw.bind("wl_shm"), raw.new(), raw.new()
        with tempfile.TemporaryFile() as f:
            f.truncate(w * h * 4)
            raw.send(shm, 0, pool, w * h * 4, fds=[f.fileno()])
        raw.send(pool, 0, buffer, 0, w, h, w * 4, 1)
        return buffer

    def _show(self, raw, buffer, title):
        """a toplevel with buffer; its wl_surface"""
        compositor, wm = raw.bind("wl_compositor"), raw.bind("xdg_wm_base")
        surface, xdg, top = raw.new(), raw.new(), raw.new()
        raw.send(compositor, 0, surface)
        raw.send(wm, 2, xdg, surface)
        raw.send(xdg, 1, top)
        raw.send(top, 2, title)
        raw.send(surface, 6)
        for obj, opcode, body in raw.sync():
            if (obj, opcode) == (xdg, 0):
                raw.send(xdg, 4, struct.unpack("=I", body)[0])      # ack_configure
        raw.send(surface, 1, buffer, 0, 0)
        raw.send(surface, 6)
        return surface

    def _releases(self, raw, buffer, seconds=0.5):
        n, end = 0, time.monotonic() + seconds
        while time.monotonic() < end:
            n += sum(e[:2] == (buffer, 0) for e in raw.sync())
            time.sleep(0.05)
        return n

    def test_commit_without_a_buffer(self, xserver, wx11):
        """showed the last one again, which the client had back already"""
        raw = RawWayland(wx11)
        buffer = self._buffer(raw, 64, 48, self.XR24)
        surface = self._show(raw, buffer, "still")
        assert self._releases(raw, buffer) == 1
        for _ in range(5):
            raw.send(surface, 6)
            raw.sync()
        assert self._releases(raw, buffer) == 0
        # the same buffer attached again is a new frame
        raw.send(surface, 1, buffer, 0, 0)
        raw.send(surface, 6)
        assert self._releases(raw, buffer) == 1
        conn = RawX11Connection(xserver.display_num)
        assert _geometry(conn, _window_named(conn, "still")) == (64, 48)

    def test_cursor(self, xserver, wx11):
        """was not shown, and its buffer never came back"""
        raw = RawWayland(wx11)
        cursor = self._buffer(raw, 64, 64, self.AR24)
        seat, pointer = raw.bind("wl_seat"), raw.new()
        raw.send(seat, 0, pointer)
        self._show(raw, self._shm_buffer(raw, 64, 48), "pointed at")
        raw.sync()
        conn = RawX11Connection(xserver.display_num)
        assert _window_named(conn, "pointed at")
        inp = Input(xserver)            # kept: closed at once, the motion can be lost
        inp.fake(MOTION_NOTIFY, x=10, y=10)
        entered, end = [], time.monotonic() + 5
        while not entered and time.monotonic() < end:
            entered = [e[2] for e in raw.sync() if e[:2] == (pointer, 0)]
        assert entered, "no wl_pointer.enter"
        compositor, surface = raw.bind("wl_compositor"), raw.new()
        raw.send(compositor, 0, surface)
        raw.send(pointer, 0, struct.unpack_from("=I", entered[0])[0], surface, 2, 3)
        raw.send(surface, 1, cursor, 0, 0)
        raw.send(surface, 6)
        assert self._releases(raw, cursor) == 1
        ext = conn.query_extension("XFIXES")
        _reply(conn, conn.send_request(struct.pack("<BBHII", ext.opcode, 0, 3, 5, 0)))
        r = _reply(conn, conn.send_request(struct.pack("<BBH", ext.opcode, X_GET_CURSOR_IMAGE, 1)))
        assert struct.unpack_from("<HHHH", r.data, 12) == (64, 64, 2, 3)

    def test_alpha_on_a_sandbox_display_without_dri3(self, xserver, tmp_path):
        """read back and copied, it lost its transparency"""
        runtime = tempfile.mkdtemp(prefix="wx11-")
        env = dict(os.environ, DISPLAY=f":{xserver.display_num}", XDG_RUNTIME_DIR=runtime)
        env.pop("WAYLAND_DISPLAY", None)
        plain, procs = XServerProcess(server_type="xvfb", asan=xserver.asan), []
        plain.start()
        try:
            procs.append(Proc([str(WX11), "--sandbox-display", f":{plain.display_num}"], env))
            line = procs[0].line()
            assert line and line.startswith("WAYLAND_DISPLAY="), (line, procs[0].stderr())
            env["WAYLAND_DISPLAY"] = line.split("=", 1)[1]
            c = Proc([str(CLIENT), "--title", "glass", "--security-context", "org.example.Boxed",
                      "--alpha", "--color", "80800000", "--dmabuf", CARD], env)
            procs.append(c)
            c.wait_for("drawn 64 48")
            conn = RawX11Connection(plain.display_num)
            win = _window_named(conn, "glass")
            assert _depth(conn, win) == 32
            assert _argb(conn, win, 5, 5) == 0x80800000
        finally:
            for p in reversed(procs):
                p.stop()
            plain.stop()
            shutil.rmtree(runtime, ignore_errors=True)


class TestHostileClient:
    """One client must not end or block WX11 for the others."""

    @pytest.fixture
    def raw(self, wx11):
        yield RawWayland(wx11)
        assert RawWayland(wx11).error() is None, "WX11 does not answer others any more"

    @pytest.mark.parametrize("opcode", [2, 3])
    def test_subsurface_relative_to_itself(self, raw, opcode):
        compositor, sub = raw.bind("wl_compositor"), raw.bind("wl_subcompositor")
        parent, child, role = raw.new(), raw.new(), raw.new()
        raw.send(compositor, 0, parent)
        raw.send(compositor, 0, child)
        raw.send(sub, 1, role, child, parent)
        raw.send(role, opcode, child)                               # place_above, place_below
        assert raw.error() == (role, 0)

    @pytest.mark.parametrize("size", [0, -1])
    def test_shm_pool_without_a_size(self, raw, size):
        shm, pool = raw.bind("wl_shm"), raw.new()
        with tempfile.TemporaryFile() as f:
            f.truncate(4096)
            raw.send(shm, 0, pool, 4096, fds=[f.fileno()])
        raw.send(pool, 2, size)                                     # resize
        assert raw.error() == (pool, 2)

    def _popup(self, raw, parent_of):
        """two surfaces that are popups; parent_of says whose parent is which"""
        compositor, wm = raw.bind("wl_compositor"), raw.bind("xdg_wm_base")
        positioner = raw.new()
        raw.send(wm, 1, positioner)
        raw.send(positioner, 1, 50, 40)
        raw.send(positioner, 2, 0, 0, 10, 10)
        surfaces = []
        for _ in parent_of:
            surface, xdg = raw.new(), raw.new()
            raw.send(compositor, 0, surface)
            raw.send(wm, 2, xdg, surface)
            surfaces.append(xdg)
        popups = []
        for xdg, parent in zip(surfaces, parent_of):
            popups.append(raw.new())
            raw.send(xdg, 2, popups[-1], surfaces[parent], positioner)
        return popups

    @pytest.mark.parametrize("parent_of", [[0], [1, 0]], ids=["itself", "each other"])
    def test_popups_without_a_toplevel(self, raw, parent_of):
        for popup in reversed(self._popup(raw, parent_of)):
            raw.send(popup, 0)                                      # destroy
        raw.sync()
