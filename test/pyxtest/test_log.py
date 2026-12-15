# SPDX-License-Identifier: MIT
#
# What the server reports when its log output cannot be written.

import os
import resource
import subprocess

import pytest


@pytest.mark.skipif(not os.path.exists("/dev/full"), reason="needs /dev/full")
def test_write_failure_names_the_reason():
    """A failed write to stderr is reported on stdout with its reason.

    glibc's strerror_r() returned the message and left the buffer alone,
    so the server printed an empty reason, and the strings' terminating
    NULs with it."""
    xvfb = os.environ.get("XVFB_PATH", "Xvfb")
    with open("/dev/full", "wb") as full:
        # an unknown option: the server prints to stderr and exits
        proc = subprocess.run(
            [xvfb, "-no-such-option"],
            stdout=subprocess.PIPE,
            stderr=full,
            timeout=30,
            env={**os.environ, "LC_ALL": "C"},
            preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_CORE, (0, 0)),
        )
    assert b"Can't write to stderr: No space left on device\n" in proc.stdout
    assert b"no-such-option" in proc.stdout
    assert b"\0" not in proc.stdout
