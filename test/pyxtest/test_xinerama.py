# SPDX-License-Identifier: MIT
#
# Tests for XINERAMA (PanoramiX / pseudoramiX) extension.

import struct

import pytest
from proto import xinerama
from xclient import Extension, X11Reply


class TestPseudoramiXGetState:
    @pytest.mark.swapped_client
    def test_xinerama_get_state_window_swapped(self, xserver, xclient_swapped):
        """
        SProcPseudoramiXGetState was missing swapl(&stuff->window).
        Without it, dixLookupWindow fails → BadWindow error.

        Fixed in commit 6c51a0f9053c ("pseudoramiX: add missing byte
        swapping in various fields").
        """
        conn = xclient_swapped

        ext = conn.query_extension(Extension.XINERAMA)
        if not ext:
            pytest.skip("XINERAMA extension not available")

        req = xinerama.GetStateRequest(
            opcode=ext.opcode,
            window=conn.root_window,
        )
        conn.send_request(req)
        resp = conn.recv_response(timeout=5.0)

        assert xserver.is_alive, "Server crashed"
        assert isinstance(resp, X11Reply), (
            f"Expected reply from GetState, got {resp} - "
            "window field not swapped → BadWindow"
        )


class TestPseudoramiXGetScreenCount:
    @pytest.mark.swapped_client
    def test_xinerama_get_screen_count_window_swapped(self, xserver, xclient_swapped):
        """
        SProcPseudoramiXGetScreenCount was missing swapl(&stuff->window).
        Without it, dixLookupWindow fails → BadWindow error.

        Fixed in commit 6c51a0f9053c ("pseudoramiX: add missing byte
        swapping in various fields").
        """
        conn = xclient_swapped

        ext = conn.query_extension(Extension.XINERAMA)
        if not ext:
            pytest.skip("XINERAMA extension not available")

        req = xinerama.GetScreenCountRequest(
            opcode=ext.opcode,
            window=conn.root_window,
        )
        conn.send_request(req)
        resp = conn.recv_response(timeout=5.0)

        assert xserver.is_alive, "Server crashed"
        assert isinstance(resp, X11Reply), (
            f"Expected reply from GetScreenCount, got {resp} - "
            "window field not swapped → BadWindow"
        )


class TestPseudoramiXGetScreenSize:
    @pytest.mark.swapped_client
    def test_xinerama_get_screen_size_fields_swapped(self, xserver, xclient_swapped):
        """
        SProcPseudoramiXGetScreenSize was missing swapl(&stuff->window)
        and swapl(&stuff->screen).  Without window swap,
        dixLookupWindow fails → BadWindow error.

        Fixed in commit 6c51a0f9053c ("pseudoramiX: add missing byte
        swapping in various fields").
        """
        conn = xclient_swapped

        ext = conn.query_extension(Extension.XINERAMA)
        if not ext:
            pytest.skip("XINERAMA extension not available")

        req = xinerama.GetScreenSizeRequest(
            opcode=ext.opcode,
            window=conn.root_window,
            screen=0,
        )
        conn.send_request(req)
        resp = conn.recv_response(timeout=5.0)

        assert xserver.is_alive, "Server crashed"
        assert isinstance(resp, X11Reply), (
            f"Expected reply from GetScreenSize, got {resp} - "
            "window/screen fields not swapped"
        )


class TestSwappedCoreRequests:
    """PanoramiX installs its handlers in ProcVector. A byte-swapped
    client's requests must reach them too, or they act on the first screen
    only."""

    @pytest.fixture
    def xserver_args(self):
        return ["+xinerama", "+byteswappedclients",
                "-screen", "0", "640x480x24", "-screen", "1", "640x480x24"]

    @pytest.mark.swapped_client
    def test_window_is_mapped_and_drawn_on_all_screens(self, xserver, xclient_swapped):
        conn = xclient_swapped
        wid, gc = conn.alloc_id(), conn.alloc_id()
        # a window on the second screen: CreateWindow, MapWindow,
        # CreateGC (red), PolyFillRectangle, GetImage of the root there
        conn.send_request(struct.pack(">BBHIIhhHHHHII", 1, 0, 8, wid, conn.root_window,
                                      700, 10, 100, 100, 0, 1, 0, 0))
        conn.send_request(struct.pack(">BBHI", 8, 0, 2, wid))
        conn.send_request(struct.pack(">BBHIIII", 55, 0, 5, gc, wid, 0x4, 0xFF0000))
        conn.send_request(struct.pack(">BBHIIhhHH", 70, 0, 5, wid, gc, 0, 0, 100, 100))
        conn.send_request(struct.pack(">BBHIhhHHI", 73, 2, 5, conn.root_window,
                                      710, 20, 1, 1, 0xFFFFFFFF))
        resp = conn.recv_response(timeout=5.0)
        assert xserver.is_alive, "Server crashed"
        assert isinstance(resp, X11Reply), f"request failed: {resp}"
        # image data keeps the server's byte order
        assert struct.unpack_from("<I", resp.data, 32)[0] & 0xFFFFFF == 0xFF0000
