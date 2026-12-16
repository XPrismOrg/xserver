# Protocol fuzzer

`xfuzz.py` sends random, mostly well-formed requests to an Xvfb of its own and
watches for crashes, hangs and sanitizer reports. It knows the requests from
xcb-proto's XML files, plus X-NAMESPACE. It never touches a running display.

Build an Xvfb with sanitizers, then run it:

    meson setup build-san -Dxvfb=true -Db_sanitize=address,undefined -Db_lundef=false
    ninja -C build-san hw/vfb/Xvfb
    test/fuzz/xfuzz.py --server build-san/hw/vfb/Xvfb --proto /usr/share/xcb \
                       --out /tmp/xfuzz --seconds 300 --seed 1

With `--namespace`, most clients are confined and permissions are enforced. Run
several seeds side by side to use more cores. `--stats` lists how often each
request was sent and refused.

A problem is saved as `find-SEED-N.txt` (the report) and `find-SEED-N.ops` (what
was sent before). To repeat it, and to cut it down to the requests it takes:

    test/fuzz/xfuzz.py --server build-san/hw/vfb/Xvfb --out /tmp/xfuzz \
                       --replay /tmp/xfuzz/find-1-0.ops --minimize

Only open `.ops` files you made yourself: they are Python pickles.

Add a test for what was fixed to `test/pyxtest/test_fuzz_findings.py`.

## WX11

`wlfuzz.py` does the same for [WX11](../../wx11/README.md): Wayland clients show
windows and popups and then send random requests, while an X client sends input
and messages to their windows. It starts an Xvfb and a wx11 of its own. Use a
debug build, which checks for overflows:

    cargo build --manifest-path wx11/Cargo.toml
    test/fuzz/wlfuzz.py --xvfb build/hw/vfb/Xvfb --wx11 wx11/target/debug/wx11 \
                        --wayland /usr/share/wayland/wayland.xml \
                        --protocols /usr/share/wayland-protocols \
                        --out /tmp/wlfuzz --seconds 300 --seed 1

`--batch SEED:N` repeats a batch that found something. Timing matters, so it may
take a few attempts. Tests for what was fixed are in `TestHostileClient` in
`test/pyxtest/test_wx11.py`.
