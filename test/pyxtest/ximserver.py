# SPDX-License-Identifier: MIT
"""A small X input method (the server side of the XIM protocol, over its X
transport) for the tests of WX11 and its fuzzer. It composes the letters
typed and turns them into text at a space; other keys it gives back."""

import struct
import threading
import time

from xclient import RawX11Connection

CLIENT_MESSAGE, KEY_PRESS, KEY_RELEASE = 33, 2, 3
PRESS_MASK, RELEASE_MASK = 1, 2
LETTERS = dict(zip([*range(24, 34), *range(38, 47), *range(52, 59)], "qwertyuiopasdfghjklzxcvbnm"))
SPACE = 65
ON_THE_SPOT, OVER_THE_SPOT = 0x402, 0x404
IC_VALUES = ("inputStyle", "clientWindow", "focusWindow", "preeditAttributes", "spotLocation")


def pad(data):
    return data + b"\0" * (-len(data) % 4)


def attributes(names):
    return b"".join(pad(struct.pack("<HHH", i, 0, len(n)) + n.encode()) for i, n in enumerate(names))


class XimServer:
    def __init__(self, display, name="test", forward=PRESS_MASK | RELEASE_MASK, sync=0,
                 styles=(0x408, ON_THE_SPOT), text=b"\x1b$(A\x56\x50\x4e\x44"):
        self.c = RawX11Connection(display)
        self.forward, self.sync, self.styles, self.text = forward, sync, styles, text
        self.heard = []             # (what, details) in order
        self.clients = []           # their windows
        self.composing = ""
        self.hold = None            # None, or a list to collect the keys not given back yet
        self.pause = 0              # between a text and the end of its composition
        self.answer = True          # answer keys at all
        self.mangle = lambda message: message       # for the fuzzer
        self.waiting = []           # events that came before a reply
        self.connected = {}         # our windows: the client's
        a = self.c.intern_atom
        self.xconnect, self.protocol, self.more = map(a, ("_XIM_XCONNECT", "_XIM_PROTOCOL", "_XIM_MOREDATA"))
        self.property, servers, me = a("TEST_XIM"), a("XIM_SERVERS"), a("@server=" + name)
        self.win = self._window()
        self.c.send_request(struct.pack("<BxH3I", 22, 4, self.win, me, 0))          # SetSelectionOwner
        self.c.send_request(struct.pack("<BBHIIIBxxxII", 18, 2, 7, self.c.root_window, servers, 4,
                                        32, 1, me))                                 # ChangeProperty, append
        # until it is so; clients may connect at once (intern_atom() would
        # take that for its reply)
        self._reply(self.c.send_request(struct.pack("<BxH", 43, 1)))                # GetInputFocus
        self.lock, self.thread = threading.RLock(), None

    # -- for tests: in a thread

    def __enter__(self):
        self.stopping = False
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()
        return self

    def _run(self):
        while not self.stopping:
            with self.lock:
                self.poll(0.01)
            time.sleep(0.002)

    def __exit__(self, *_):
        if self.thread:
            self.stopping = True
            self.thread.join()
            self.thread = None
            self.c.close()

    def wait_for(self, what, timeout=5.0):
        """the details of the next *what*, forgetting what came before"""
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            with self.lock:
                for i, (w, details) in enumerate(self.heard):
                    if w == what:
                        del self.heard[:i + 1]
                        return details
            time.sleep(0.01)
        raise AssertionError(f"the input method heard no {what} (but {self.heard})")

    def give_back(self):
        """the keys in hold"""
        with self.lock:
            for win, ic, event in self.hold:
                self._key_back(win, ic, event)
            self.hold = None

    # -- the protocol

    def poll(self, timeout):
        r = self.waiting.pop(0) if self.waiting else self.c.recv_response(timeout=timeout)
        if r is None or getattr(r, "response_type", 0) & 0x7F != CLIENT_MESSAGE:
            return
        form, (win, kind) = r.data[1], struct.unpack_from("<II", r.data, 4)
        if kind == self.xconnect and form == 32:
            client = struct.unpack_from("<I", r.data, 12)[0]
            ours = self._window()
            self.connected[ours] = client
            self.clients.append(ours)
            self._event(client, self.xconnect, 32, struct.pack("<5I", ours, 0, 0, 20, 0))
        elif kind == self.protocol and win in self.connected:
            data = r.data[12:32]
            if form == 32:
                length, prop = struct.unpack_from("<II", data)
                seq = self.c.send_request(struct.pack("<BBHIIIII", 20, 1, 6, win, prop, 0, 0, length))
                g = self._reply(seq)
                if g is None:
                    return
                n = struct.unpack_from("<I", g.data, 16)[0]
                data = g.data[32:32 + n]
            while len(data) >= 4:
                opcode, _, length = struct.unpack_from("<BBH", data)
                if not opcode:
                    break
                self._message(win, opcode, data[4:4 + length * 4])
                data = data[4 + length * 4:]

    def _reply(self, seq):
        """the reply to a request, or None; events before it are kept"""
        while (r := self.c.recv_response(timeout=5)) is not None:
            if getattr(r, "response_type", 0) == 1 and r.sequence == seq:
                break
            self.waiting.append(r)
        return r

    def _window(self):
        """(create_window() of the connection drops the events that come)"""
        win = self.c.alloc_id()
        self.c.send_request(struct.pack("<BBHIIhhHHHHII", 1, 0, 8, win, self.c.root_window, -9, -9, 1, 1,
                                        0, 2, 0, 0))            # InputOnly
        return win

    def _event(self, win, kind, form, data):
        ev = struct.pack("<BBHII", CLIENT_MESSAGE, form, 0, win, kind) + data.ljust(20, b"\0")
        self.c.send_request(struct.pack("<BBHII", 25, 0, 11, win, 0) + ev)

    def send(self, ours, opcode, body):
        body = pad(body)
        data = self.mangle(struct.pack("<BBH", opcode, 0, len(body) // 4) + body)
        client = self.connected[ours]
        if len(data) <= 20:
            self._event(client, self.protocol, 8, data)
        elif len(data) <= 60:               # in parts
            while len(data) > 20:
                self._event(client, self.more, 8, data[:20])
                data = data[20:]
            self._event(client, self.protocol, 8, data)
        else:
            self.c.send_request(struct.pack("<BBHIIIBxxxI", 18, 2, 6 + len(pad(data)) // 4, client,
                                            self.property, 31, 8, len(data)) + pad(data))
            self._event(client, self.protocol, 32, struct.pack("<II", len(data), self.property))

    def commit(self, ours, ic, text):
        self.send(ours, 63, struct.pack("<HHHH", 1, ic, 2, len(text)) + text)

    def preedit(self, ours, ic, text, first, length, caret):
        self.send(ours, 75, struct.pack("<HHiiiIH", 1, ic, caret, first, length, 2, len(text)) + text)

    def _key_back(self, win, ic, event):
        self.send(win, 60, struct.pack("<HHHH", 1, ic, 0, 0) + event)

    def _message(self, win, opcode, body):
        if opcode == 1:                                         # CONNECT
            self.send(win, 2, struct.pack("<HH", 1, 0))
        elif opcode == 30:                                      # OPEN
            im, ic = attributes(["queryInputStyle"]), attributes(IC_VALUES)
            self.send(win, 31, struct.pack("<HH", 1, len(im)) + im + struct.pack("<HH", len(ic), 0) + ic)
            self.send(win, 37, struct.pack("<HHII", 1, 0, self.forward, self.sync))
        elif opcode == 38:                                      # ENCODING_NEGOTIATION
            self.send(win, 39, struct.pack("<HHhH", 1, 0, 0, 0))
        elif opcode == 44:                                      # GET_IM_VALUES
            value = struct.pack("<HH", len(self.styles), 0) + struct.pack(f"<{len(self.styles)}I", *self.styles)
            self.send(win, 45, struct.pack("<HHHH", 1, len(value) + 4, 0, len(value)) + value)
        elif opcode == 50:                                      # CREATE_IC
            values = self._values(body[4:])
            self.ics = getattr(self, "ics", 0) + 1
            self.heard.append(("create", (self.ics, values)))
            self.send(win, 51, struct.pack("<HH", 1, self.ics))
        if len(body) < 4 or opcode < 50:
            return
        ic = struct.unpack_from("<H", body, 2)[0]
        if opcode == 54:                                        # SET_IC_VALUES
            values = self._values(body[8:])
            nested = self._values(values.get("preeditAttributes", b""))
            if "spotLocation" in nested:
                self.heard.append(("spot", struct.unpack("<hh", nested["spotLocation"])))
        elif opcode in (52, 58, 59, 64):
            self.heard.append(({52: "destroy", 58: "focus", 59: "unfocus", 64: "reset"}[opcode], ic))
            self.composing = ""
        elif opcode == 60:                                      # FORWARD_EVENT
            flag = struct.unpack_from("<H", body, 4)[0]
            event = body[8:40]
            self.heard.append(("key", (event[0], event[1])))
            if not self.answer:
                return
            if self.hold is not None:
                self.hold.append((win, ic, event))
            elif not self._compose(win, ic, event):
                self._key_back(win, ic, event)
            if flag & 1:
                self.send(win, 62, struct.pack("<HH", 1, ic))   # SYNC_REPLY

    def _values(self, data):
        out = {}
        while len(data) >= 4:
            i, n = struct.unpack_from("<HH", data)
            if i < len(IC_VALUES):
                out[IC_VALUES[i]] = data[4:4 + n]
            data = data[4 + len(pad(b"x" * n)):]
        return out

    def _compose(self, win, ic, event):
        pressed, letter = event[0] == KEY_PRESS, LETTERS.get(event[1])
        n = len(self.composing)
        if not letter and not (event[1] == SPACE and n):
            return False
        if not pressed:
            return True
        if letter:
            self.composing += letter
            self.preedit(win, ic, letter.encode(), n, 0, n + 1)
        else:
            self.composing = ""
            self.commit(win, ic, self.text)
            time.sleep(self.pause)
            self.preedit(win, ic, b"", 0, n, 0)
        return True
