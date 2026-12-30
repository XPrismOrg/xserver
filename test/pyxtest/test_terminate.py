# SPDX-License-Identifier: MIT
#
# Whether the server ends with its last client: -terminate and -noreset.

import socket
import struct
import time

import pytest
from xserver import XServerProcess

# Long enough for a server that ends to be gone, sanitizers included.
GONE_WITHIN = 10
STAYS_FOR = 1.5


def connect_and_leave(server):
    """One client that comes and goes, as xrdb does at the start of a session."""
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(10)
        client.connect(f"/tmp/.X11-unix/X{server.display_num}")
        client.sendall(struct.pack("<BxHHHHxx", ord("l"), 11, 0, 0, 0))
        assert client.recv(1) == b"\x01", "the server lets the client in"


def ends(server, within):
    until = time.monotonic() + within
    while time.monotonic() < until:
        if not server.is_alive:
            return True
        time.sleep(0.05)
    return False


@pytest.mark.parametrize("args", [["-terminate"], ["-noreset", "-terminate"]])
def test_terminate_ends_with_the_last_client(args):
    with XServerProcess(extra_args=args) as server:
        connect_and_leave(server)
        assert ends(server, GONE_WITHIN), f"{args}: still running"


@pytest.mark.parametrize("args", [[], ["-noreset"], ["-terminate", "-noreset"]])
def test_stays_without_clients(args):
    """The last of the two options counts.

    NixOS starts the server with -terminate, and a display manager that adds
    -noreset lost the server when the first program of a session ended."""
    with XServerProcess(extra_args=args) as server:
        connect_and_leave(server)
        assert not ends(server, STAYS_FOR), f"{args}: gone with its last client"
        connect_and_leave(server)
