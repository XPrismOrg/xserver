# SPDX-License-Identifier: MIT
#
# Requests that crashed or hung the server, found with test/fuzz/xfuzz.py.
# Most need no extension or permission that an ordinary client wouldn't have.

import struct

import pytest
from xclient import Extension, RawX11Connection, X11Error

ROOT_COOKIE = b"\x11" * 16
BOX_COOKIE = b"\x22" * 16
COOKIE_PROTO = b"MIT-MAGIC-COOKIE-1"

BAD_VALUE = 2
BAD_DRAWABLE = 9
BAD_ACCESS = 10
BAD_LENGTH = 16

XKB_USE_CORE_KBD, XKB_USE_CORE_PTR = 0x100, 0x200


class Client:
    """builds requests, and checks that the server still answers"""

    def __init__(self, conn):
        self.conn = conn
        self.bo = conn._byte_order

    def send(self, opcode, data, fmt, *args, rest=b""):
        body = struct.pack(self.bo + fmt, *args) + rest
        body += b"\0" * (-len(body) % 4)
        return self.conn.send_request(
            struct.pack(self.bo + "BBH", opcode, data, 1 + len(body) // 4) + body
        )

    def sync(self, timeout=5.0):
        """the errors up to now, and the reply to GetInputFocus"""
        seq = self.send(43, 0, "")
        errors = []
        while True:
            r = self.conn.recv_response(timeout=timeout)
            assert r is not None, "the server crashed or hangs"
            if isinstance(r, X11Error):
                errors.append(r.error_code)
            elif r.response_type == 1 and r.sequence == seq:
                return errors, r

    def errors(self):
        return self.sync()[0]

    def ext(self, name):
        ext = self.conn.query_extension(name)
        if not ext:
            pytest.skip(f"{name} not available")
        return ext.opcode

    def window(self, w=100, h=80, x=10, y=10):
        wid = self.conn.alloc_id()
        self.send(1, 0, "IIhhHHHHII", wid, self.conn.root_window, x, y, w, h, 0, 1, 0, 0)
        self.send(8, 0, "I", wid)
        return wid

    def pixmap(self, w, h, depth):
        pid = self.conn.alloc_id()
        self.send(53, depth, "IIHH", pid, self.conn.root_window, w, h)
        return pid

    def gc(self, drawable):
        gid = self.conn.alloc_id()
        self.send(55, 0, "III", gid, drawable, 0)
        return gid


@pytest.fixture
def client(xclient):
    return Client(xclient)


@pytest.fixture
def swapped(xclient_swapped):
    return Client(xclient_swapped)


class TestCore:
    def test_cursor_without_mask(self, client):
        source = client.pixmap(16, 16, 1)
        client.send(93, 0, "III8H", client.conn.alloc_id(), source, 0, *[0] * 8)
        assert client.errors() == []

    @pytest.mark.parametrize("size", [(0x20, 0xFFFF), (0xFFFF, 0x20), (0xFFFF, 0xFFFF)])
    def test_copy_area_larger_than_a_coordinate(self, client, size):
        win = client.window(y=-10)
        pixmap = client.pixmap(64, 48, client.conn.root_depth)
        gc = client.gc(win)
        client.send(62, 0, "IIIhhhhHH", win, pixmap, gc, 64, 24, 3, 2, *size)
        client.send(62, 0, "IIIhhhhHH", pixmap, win, gc, 3, 2, 64, 24, *size)
        assert client.errors() == []

    def test_shape_of_the_root_window(self, client):
        """SHAPE ignores the root window, XFIXES has a request for the same"""
        client.ext(Extension.SHAPE)
        xfixes = client.ext(Extension.XFIXES)
        client.send(xfixes, 0, "II", 5, 0)
        client.conn.recv_response()
        region = client.conn.alloc_id()
        client.send(xfixes, 5, "IhhHH", region, 5, 5, 20, 20)
        for kind in (0, 1, 2):
            client.send(xfixes, 21, "IBxxxhhI", client.conn.root_window, kind, 0, 0, region)
        client.window()
        assert client.errors() == []


class TestWideDashes:
    """mi/miwideline.c: lines can be 65535 pixels wide, with a dash per pixel"""

    ON_OFF, DOUBLE = 1, 2
    BUTT, ROUND, PROJECTING = 1, 2, 3
    COPY, XOR = 3, 6

    def _gc(self, client, width, style, cap, dash, function=COPY):
        gc = client.conn.alloc_id()
        # function, foreground, background, line width, line and cap style, dashes
        client.send(55, 0, "IIIIIIIIII", gc, client.conn.root_window,
                    1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 21,
                    function, 0xffffff, 0x808080, width, style, cap, dash)
        return gc

    @pytest.mark.parametrize("style,cap,function", [
        (DOUBLE, BUTT, COPY),
        (DOUBLE, BUTT, XOR),
        (ON_OFF, ROUND, XOR),
    ], ids=["double", "double xor", "round xor"])
    def test_widest_dashed_rectangle(self, client, style, cap, function):
        """took from 18 s to minutes, and all the memory with xor"""
        window = client.window()
        client.send(8, 0, "I", window)
        gc = self._gc(client, 65535, style, cap, 1, function)
        client.send(67, 0, "IIhhHH", window, gc, -5000, -7000, 32000, 31000)
        assert client.sync(timeout=15.0)[0] == []

    def test_projecting_cap_of_a_closed_shape(self, client):
        """the cap took its x for y, and drew more rows than it had room for"""
        pixmap = client.conn.alloc_id()
        client.send(53, 24, "IIHH", pixmap, client.conn.root_window, 420, 420)
        # the cap is drawn when the dashes end in a gap: try some lengths
        for dash in range(20, 250, 10):
            gc = self._gc(client, 30, self.ON_OFF, self.PROJECTING, dash)
            for x, y in (300, 20), (20, 300):
                for dx, dy in (60, 25), (-60, 25), (60, -25), (-60, -25):
                    client.send(65, 0, "IIhhhhhhhh", pixmap, gc, x, y, x + dx, y + dy,
                                x + dy, y + dx, x, y)
            client.send(60, 0, "I", gc)
            assert client.errors() == []

    def test_wide_line_does_not_wrap_around(self, client):
        """the part beyond 32767 came back on the other side"""
        pixmap = client.conn.alloc_id()
        client.send(53, 24, "IIHH", pixmap, client.conn.root_window, 50, 50)
        black = self._gc(client, 0, 0, self.BUTT, 4)
        client.send(56, 0, "III", black, 1 << 2, 0)
        client.send(70, 0, "IIhhHH", pixmap, black, 0, 0, 50, 50)
        gc = self._gc(client, 65535, 0, self.BUTT, 4)
        # from (20000, 20000) down to the right: the near edge is 0.7 * 32767
        # away from its start, so that this is all inside the line
        client.send(65, 0, "IIhhhh", pixmap, gc, 20000, -20000, -20000, 20001)
        client.send(73, 2, "IhhHHI", pixmap, 0, 0, 50, 50, 0xffffff)
        reply = client.conn.recv_response(timeout=15.0)
        assert set(struct.unpack_from("<2500I", reply.data, 32)) == {0xffffff}

    @pytest.mark.parametrize("function", [COPY, XOR], ids=["copy", "xor"])
    @pytest.mark.parametrize("vertical", [False, True], ids=["horizontal", "vertical"])
    @pytest.mark.parametrize("backwards", [False, True], ids=["from", "to"])
    def test_cap_beyond_the_coordinates(self, client, function, vertical, backwards):
        """a cap that starts before -32768 made all of the line vanish"""
        pixmap = client.conn.alloc_id()
        client.send(53, 24, "IIHH", pixmap, client.conn.root_window, 50, 50)
        black = self._gc(client, 0, 0, self.BUTT, 4)
        client.send(56, 0, "III", black, 1 << 2, 0)
        client.send(70, 0, "IIhhHH", pixmap, black, 0, 0, 50, 50)
        gc = self._gc(client, 20, 0, self.PROJECTING, 4, function)
        points = [(-32765, 25), (200, 25)]
        if backwards:
            points.reverse()
        # a third point: xor then collects the spans of the whole line
        points.append((points[-1][0], 300))
        if vertical:
            points = [(y, x) for x, y in points]
        client.send(65, 0, "IIhhhhhh", pixmap, gc, *(v for p in points for v in p))
        client.send(73, 2, "IhhHHI", pixmap, 10, 10, 1, 1, 0xffffff)
        inside = struct.unpack_from("<I", client.conn.recv_response().data, 32)[0]
        client.send(73, 2, "IhhHHI", pixmap, 25, 25, 1, 1, 0xffffff)
        middle = struct.unpack_from("<I", client.conn.recv_response().data, 32)[0]
        client.send(73, 2, "IhhHHI", pixmap, 2, 2, 1, 1, 0xffffff)
        outside = struct.unpack_from("<I", client.conn.recv_response().data, 32)[0]
        assert (inside, middle, outside) == (0, 0xffffff, 0)


class TestExtensions:
    def test_render_filter_of_a_swapped_client(self, swapped):
        """the parameters were counted with the length as the client wrote it"""
        render = swapped.ext(Extension.RENDER)
        picture = swapped.conn.alloc_id()
        swapped.send(render, 33, "IHHHH", picture, 1, 2, 3, 4)
        swapped.send(render, 30, "IHxx", picture, 11, rest=b"convolution\0" +
                     struct.pack(">III", 0x10000, 0x10000, 0x10000))
        swapped.errors()

    def test_bad_glyphs_without_a_table(self, client):
        render = client.ext(Extension.RENDER)
        client.send(render, 1, "")
        reply = client.conn.recv_response()
        count = struct.unpack_from("<I", reply.data, 8)[0]
        a8 = next(f for f, _, depth in (struct.unpack_from("<IBB", reply.data, 32 + 28 * n)
                                        for n in range(count)) if depth == 8)
        first, glyphs = client.conn.alloc_id(), client.conn.alloc_id()
        client.send(render, 17, "II", first, a8)
        client.send(render, 17, "II", glyphs, a8)
        client.send(render, 20, "IIIHHhhhh", first, 1, 1, 4, 4, 0, 0, 4, 0, rest=b"\x40" * 16)
        client.send(render, 19, "I", first)     # the last glyph: their table is freed
        # the image is larger than it has to be: BadLength, with a glyph made
        client.send(render, 20, "IIIHHhhhh", glyphs, 1, 1, 4, 4, 0, 0, 4, 0, rest=b"\x80" * 64)
        assert client.errors() == [BAD_LENGTH]

    @pytest.mark.parametrize("test_type,delta", [(2, 1), (3, -1)])
    def test_alarm_far_from_its_counter(self, client, test_type, delta):
        """the next value was found by adding up, here 2^62 times"""
        sync = client.ext(Extension.SYNC)
        client.send(sync, 0, "BBxx", 3, 1)
        client.conn.recv_response()
        counter, alarm = client.conn.alloc_id(), client.conn.alloc_id()
        value = (1 << 62) * delta
        client.send(sync, 2, "IiI", counter, value >> 32, value & 0xFFFFFFFF)
        # counter, test value 0, test type, delta
        client.send(sync, 8, "IIIiIIiI", alarm, 1 | 4 | 8 | 16, counter, 0, 0, test_type,
                    delta >> 32, delta & 0xFFFFFFFF)
        assert client.errors() == []
        client.send(sync, 10, "I", alarm)
        reply = client.conn.recv_response()
        while reply.response_type != 1:         # the AlarmNotify
            reply = client.conn.recv_response()
        hi, lo = struct.unpack_from("<iI", reply.data, 16)
        assert (hi << 32) + lo == value + delta

    def test_dri2_without_a_driver(self, client):
        dri2 = client.ext(Extension.DRI2)
        win = client.window()
        client.send(dri2, 3, "I", win)                          # CreateDrawable
        client.send(dri2, 8, "IIIIIII", win, 0, 0, 0, 0, 0, 0)  # SwapBuffers
        client.send(dri2, 11, "III", win, 0, 1)                 # WaitSBC
        client.send(dri2, 13, "II", win, 1 << 24)               # GetParam
        assert len(client.errors()) == 4

    def test_glx_vendor_private_for_a_missing_screen(self, client):
        glx = client.ext(Extension.GLX)
        # CreateContextWithConfigSGIX on screen 99
        client.send(glx, 16, "IIIIIIIBxxx", 65541, 0, client.conn.alloc_id(), 1, 99, 0x8014, 0, 0)
        assert client.errors() == [BAD_VALUE]


class TestInput:
    @staticmethod
    def _add_master(client, xi, enable):
        """returns the ids of the new pointer and keyboard"""
        before = set(TestInput._devices(client, xi))
        # XIChangeHierarchy: XIAddMaster "new", sendCore
        client.send(xi, 43, "BxxxHHHBB", 1, 1, 3, 3, 1, enable, rest=b"new\0")
        assert client.errors() == []
        new = sorted(set(TestInput._devices(client, xi)) - before)
        return new[0], new[1]

    @staticmethod
    def _devices(client, xi):
        client.send(xi, 48, "Hxx", 0)                                   # XIQueryDevice
        data = client.conn.recv_response().data
        at, ids = 32, {}
        for _ in range(struct.unpack_from(client.bo + "H", data, 8)[0]):
            dev, use, _att, classes, name = struct.unpack_from(client.bo + "5H", data, at)
            ids[dev] = use, data[at + 12:at + 12 + name]
            at += 12 + (name + 3) // 4 * 4
            for _ in range(classes):
                at += 4 * struct.unpack_from(client.bo + "H", data, at + 2)[0]
        return ids

    def _enable(self, client, xi, dev, on):
        client.send(16, 0, "HH", 14, 0, rest=b"Device Enabled\0\0")     # InternAtom
        atom = struct.unpack_from(client.bo + "I", client.conn.recv_response().data, 8)[0]
        client.send(xi, 57, "HBBIII", dev, 0, 8, atom, 19, 1, rest=bytes([on, 0, 0, 0]))

    @pytest.mark.parametrize("which", [0, 1])
    def test_client_pointer_that_is_switched_off(self, client, which):
        xi = client.ext(Extension.XI)
        dev = self._add_master(client, xi, enable=0)[which]
        client.send(xi, 44, "IHxx", 0, dev)                             # XISetClientPointer
        client.send(38, 0, "I", client.conn.root_window)                # QueryPointer
        assert len(client.errors()) == 1

    @pytest.mark.parametrize("which", [0, 1])
    def test_client_pointer_is_switched_off(self, client, which):
        xi = client.ext(Extension.XI)
        devs = self._add_master(client, xi, enable=1)
        client.send(xi, 44, "IHxx", 0, devs[0])
        assert client.errors() == []
        for on in (0, 1, 0):
            self._enable(client, xi, devs[which], on)
            client.send(43, 0, "")                                      # GetInputFocus
            client.send(44, 0, "")                                      # QueryKeymap
            client.send(127, 0, "", rest=b"\0" * 4)                     # any error
            client.errors()

    def test_pointer_without_its_keyboard(self, client):
        xi = client.ext(Extension.XI)
        pointer, _keyboard = self._add_master(client, xi, enable=0)
        self._enable(client, xi, pointer, 1)
        client.send(xi, 44, "IHxx", 0, pointer)
        assert client.errors() == []
        client.send(44, 0, "")                                          # QueryKeymap
        client.send(4, 0, "I", 1)                                       # DestroyWindow: BadWindow
        assert client.errors() == [3]

    @pytest.mark.parametrize("which", [0, 1])
    def test_remove_a_switched_off_master_with_a_device(self, client, which):
        """The attached device kept a pointer to the master."""
        xi = client.ext(Extension.XI)
        masters = self._add_master(client, xi, enable=1)
        self._enable(client, xi, masters[1], 0)
        self._enable(client, xi, masters[0], 0)
        kind = (3, 4)[which]                                            # XISlavePointer, -Keyboard
        slave = next(dev for dev, (use, name) in self._devices(client, xi).items()
                     if use == kind and b"XTEST" not in name)
        client.send(xi, 43, "B3x" "HHHH", 1, 3, 2, slave, masters[which])   # XIAttachSlave
        client.send(xi, 43, "B3x" "HHHBxHH", 1, 2, 3, masters[which], 2, 0, 0)  # XIRemoveMaster
        assert client.errors() == []
        devices = self._devices(client, xi)
        assert masters[which] not in devices
        assert devices[slave][0] == 5                                   # XIFloatingSlave

    def test_detach_and_attach_again(self, client):
        """Leaked the sprite's window list and cursor (seen with detect_leaks=1)."""
        xi = client.ext(Extension.XI)
        slave = next(dev for dev, (use, name) in self._devices(client, xi).items()
                     if use == 3 and b"XTEST" not in name)
        for _ in range(3):
            client.send(xi, 43, "B3x" "HHHxx", 1, 4, 2, slave)          # XIDetachSlave
            client.send(xi, 43, "B3x" "HHHH", 1, 3, 2, slave, 2)        # XIAttachSlave
        client.send(xi, 43, "B3x" "HHHxx", 1, 4, 2, slave)
        self._enable(client, xi, slave, 0)
        self._enable(client, xi, slave, 1)
        assert client.errors() == []
        assert self._devices(client, xi)[slave][0] == 3

    def _xkb(self, client):
        xkb = client.ext(Extension.XKB)
        client.send(xkb, 0, "HH", 1, 0)
        client.conn.recv_response()
        return xkb

    def test_core_keyboard_follows_itself(self, client):
        xi = client.ext(Extension.XI)
        client.send(xi, 47, "HH", 2, 3)                         # XIQueryVersion
        client.conn.recv_response()
        win = client.window()
        client.send(42, 2, "II", win, 0)                        # SetInputFocus
        client.send(xi, 21, "IIBBxx", 3, 0, 3, 3)               # SetDeviceFocus: FollowKeyboard
        errors, reply = client.sync()
        assert errors == []
        assert struct.unpack_from("<I", reply.data, 8)[0] == win
        # its window goes, with the same as what to revert to
        client.send(xi, 21, "IIBBxx", win, 0, 3, 3)
        client.send(4, 0, "I", win)
        errors, reply = client.sync()
        assert errors == []
        assert struct.unpack_from("<I", reply.data, 8)[0] in (0, 1, client.conn.root_window)

    def test_set_map_of_a_swapped_client(self, swapped):
        """The length was taken as the client wrote it: 17 words looked like 4352, and
        what is after the 16 KiB input buffer was read."""
        xkb = self._xkb(swapped)
        body = struct.pack(">HHH6BH", XKB_USE_CORE_KBD, 1 << 1, 0, 8, 255, 0, 0, 8, 100, 0)
        body += b"\0" * (32 - len(body))
        # the first key's symbols; the count wasn't swapped either
        body += struct.pack("=4BBBH", 0, 0, 0, 0, 1, 1, 4100)
        swapped.send(xkb, 9, "", rest=body + b"\0" * 24)
        assert swapped.errors() == [BAD_LENGTH]

    @pytest.mark.parametrize("order", ["client", "swapped"])
    def test_set_map_works(self, request, xserver, order):
        c = request.getfixturevalue(order)
        xkb = self._xkb(c)
        # key 100: one group of type ONE_LEVEL, with the symbol "a"
        body = struct.pack(c.bo + "HHH6BH", XKB_USE_CORE_KBD, 1 << 1, 0, 8, 255, 0, 0, 100, 1, 1)
        body += b"\0" * (32 - len(body))
        body += struct.pack(c.bo + "4BBBHI", 0, 0, 0, 0, 1, 1, 1, 0x61)
        c.send(xkb, 9, "", rest=body)
        assert c.errors() == []
        c.send(101, 0, "BBxx", 100, 1)          # GetKeyboardMapping
        reply = c.conn.recv_response()
        while reply.response_type != 1:         # MappingNotify
            reply = c.conn.recv_response()
        assert struct.unpack_from(c.bo + "I", reply.data, 32)[0] == 0x61

    def test_xkb_events_of_a_pointer_after_the_client_left(self, xserver, client):
        """the client stayed on the pointer's list"""
        xkb = self._xkb(client)
        other = Client(RawX11Connection(xserver.display_num))
        self._xkb(other)
        # SelectEvents: ExtensionDeviceNotify of the core pointer
        other.send(xkb, 1, "HHHHHH", XKB_USE_CORE_PTR, 1 << 11, 0, 1 << 11, 0, 0)
        assert other.errors() == []
        other.conn.close()
        client.sync()
        # SetDeviceInfo: one button action, so that the event is sent
        for _ in range(3):
            client.send(xkb, 25, "HBBHH", XKB_USE_CORE_PTR, 0, 1, 2, 0, rest=b"\0" * 8)
            client.sync()


class TestNamespace:
    @pytest.fixture
    def xserver_args(self, tmp_path):
        conf = tmp_path / "ns.conf"
        conf.write_text(f"auth {COOKIE_PROTO.decode()} {ROOT_COOKIE.hex()}\n"
                        f"namespace box root\n  auth {COOKIE_PROTO.decode()} {BOX_COOKIE.hex()}\n")
        return ["-namespace", str(conf)]

    @pytest.mark.parametrize("how", ["subwindows", "destroy", "reparent"])
    def test_virtual_root_stays(self, xserver, how):
        root = Client(RawX11Connection(xserver.display_num, auth=(COOKIE_PROTO, ROOT_COOKIE)))
        box = Client(RawX11Connection(xserver.display_num, auth=(COOKIE_PROTO, BOX_COOKIE)))
        root.send(15, 0, "I", root.conn.root_window)            # QueryTree
        tree = root.conn.recv_response()
        virtual = struct.unpack_from("<I", tree.data, 32)[0]

        if how == "subwindows":
            root.send(5, 0, "I", root.conn.root_window)
        elif how == "destroy":
            root.send(4, 0, "I", virtual)
        else:
            parent = root.window()
            root.send(7, 0, "IIhh", virtual, parent, 0, 0)
            root.send(4, 0, "I", parent)
        assert root.errors() == [BAD_ACCESS]

        # ChangeProperty and GetProperty of its root: goes to the virtual one
        box.send(18, 0, "IIIBxxxI", box.conn.root_window, 39, 31, 8, 4, rest=b"test")
        box.send(20, 0, "IIIII", box.conn.root_window, 39, 31, 0, 1)
        reply = box.conn.recv_response()
        assert not isinstance(reply, X11Error), reply
        assert reply.data[32:36] == b"test"
