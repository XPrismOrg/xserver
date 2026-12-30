<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="doc/logo/logo-dark.svg">
    <img src="doc/logo/logo-light.svg" alt="XPrism" width="420" align="middle">
  </picture>
  &nbsp;&nbsp;
  <a href="doc/logo/3d"><img src="doc/logo/3d/xprism-3d.gif" alt="The XPrism mark in 3D, spinning" width="120" align="middle"></a>
</p>

<p align="center">
  <a href="https://github.com/XPrismOrg/xserver/actions/workflows/xprism.yml"><img src="https://github.com/XPrismOrg/xserver/actions/workflows/xprism.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/license-MIT%2FX11-blue" alt="License: MIT/X11">
</p>

XPrism is an X11 display server for Linux and the BSDs. It is a fork of
[XLibre](https://github.com/X11Libre/xserver), which continues the X.Org
Server.

The goal is to keep the X11 protocol and the software built on it, and to
add what X11 has always lacked: control over what each application is
allowed to do. A client on a classic X server can read the screen, log
keystrokes and send input to other applications. XPrism keeps those
abilities available, but the server decides which clients hold them, based
on a policy set by the user or the sandbox that launched the application.

**Secure:** by default the server keeps sandboxed applications away from the
screen, input and windows of others, and asks or refuses when one wants
more. Every one of these checks has a test, and CI runs the server under
memory-error and leak checkers and sends it random requests.

**ISO C11:** the server is written in standard C and built with
`-std=c11`, not the GNU dialect. A few compiler extensions are left, such
as attributes and inline assembly.

XPrism runs as a regular X server with everything XLibre provides, and
adds the features below. [CHANGES-FROM-XORG.md](CHANGES-FROM-XORG.md)
lists every difference from the X.Org Server, including what was
removed.

The current version is **26.12.2027**. Versions are `YY.MM.NN`, the NNth
release of that month, with `.PP` added for patch releases (`26.11.01.01`). The last
release of a year can have the next year for its number, as this one.

## Screenshots

![Xfce on XPrism with two namespaces: a terminal with the server's details, vkcube on an NVIDIA GPU, the XPrism logo in 3D, glxgears, a terminal in a sandbox namespace that is refused access to the other windows, and the Wayland terminal foot](doc/screenshots/xprism-desktop.png)

*Xfce on XPrism 26.12.03, on Xvfb, captured by the
server itself. The session runs in the root namespace; the terminal in
the middle runs in a namespace called `sandbox` and is refused any look
at the other windows. vkcube renders with Vulkan on an NVIDIA GPU,
glxgears and the [3D logo](doc/logo/3d) with OpenGL (in software, as
Xvfb has no DRI3), and foot is a Wayland application shown as an X
window by [WX11](wx11/README.md).*

![Xfce 4.20 on XPrism: a terminal with the server's details, vkcube on an NVIDIA GPU, glxgears on an AMD GPU, the XPrism logo, Thunar, and the Wayland terminal foot](doc/screenshots/xfce.png)

*Xfce 4.20 on XPrism on a laptop panel, captured from the display
hardware (kmsgrab), not from the X server. glxgears renders on the AMD
iGPU that drives the panel, vkcube on the NVIDIA GPU through PRIME, and
foot is a Wayland application shown as an X window by
[WX11](wx11/README.md). xfwm4 manages the windows.*

## Features

### Application isolation

Clients can be placed in namespaces (based on XLibre's Xnamespace). A
client in a namespace has its own clipboard and cannot see or reach the
windows, input or screen contents of other namespaces. See
[doc/Xnamespace.md](doc/Xnamespace.md).

### Launcher-assigned identity

A sandbox launcher can hand the server a socket that is bound to a
namespace and an application ID. Clients connecting through it are
placed there before their first request and cannot choose a different
identity. See [doc/Xnamespace-protocol.md](doc/Xnamespace-protocol.md)
and [utils/xns-listen](utils/xns-listen/README.md).

### Capabilities

XPrism defines twelve permissions, such as `capture.screen`,
`input.inject` and `clipboard.read`, each checked at the point where the
protocol performs the action. They are granted per namespace, can be
limited per launcher socket, and can be changed at runtime. They are
enforced by default; `-capmode audit` only logs what would be denied, and
a permission agent can ask the user. See [doc/capabilities.md](doc/capabilities.md).

[XPrism Control](https://github.com/XPrismOrg/xprism-control) shows and
changes namespaces, permissions, connected applications and display
settings while the server runs, in a window (`xprism-control-panel`) or a
terminal (`xprismctl`), and can answer the permission prompts.

### Modern display handling

Atomic modesetting is available (Option "Atomic"; off by default, see
[doc/troubleshooting.md](doc/troubleshooting.md)), and variable refresh rate (FreeSync) works.
Use `-dpi auto` to publish each output's physical DPI through RandR.

### GPUs, the standard way

A GPU on a modern kernel driver (AMD `amdgpu`, Intel `i915` and `xe`,
NVIDIA) needs no vendor X driver: modesetting drives its displays, glamor
accelerates it on the vendor's EGL and GBM, and applications render
through DRI3 and Present with explicit sync. This includes NVIDIA's
OpenGL: XPrism makes glvnd pick NVIDIA's library, which renders over
DRI3 and Present as it does on Xwayland, also as a PRIME offload GPU
behind an integrated one. Older GPUs keep their X drivers. NVIDIA's
proprietary X driver still works, as an opt-in (`IgnoreABI`), because it
bypasses XPrism's namespace checks. See
[CHANGES-FROM-XORG.md](CHANGES-FROM-XORG.md).

### Wayland applications

[WX11](wx11/README.md) runs Wayland applications as ordinary X windows,
managed by any X11 window manager: toplevels (with maximize, fullscreen
and their own title bars), popups, subsurfaces, keyboard, pointer and
cursors, the clipboard and primary selection in any type,
drag and drop from X applications, transparency, fractional scaling,
input methods such as fcitx5 and ibus, pointer lock for games, and
keeping the screen on for video players. Each Wayland
application gets an X connection of its own, so XPrism's permissions
apply to it like to any X client, and sandboxed ones (via
`wp_security_context_v1`) land in a namespace.

### Touchscreens

XPrism handles multiple simultaneous touches in X11. Composited desktops
show faint contact indicators, trails, and hold feedback. Pointer-only
windows support tap, drag, and right-click on release after a stationary
hold. Touchscreen input has been verified on physical hardware. WX11
forwards multitouch to Wayland applications, with automated coverage for
simultaneous contacts and device reconnects.

### Platform abstraction layer

The [platform layer](doc/pal.md) provides peer credentials and process
information to XPrism and supplies Linux sandbox classification to
Xnamespace. Xorg manages sessions and device discovery through its DDX
backends.

## Supported platforms

| Platform | Status |
|---|---|
| Linux | Full test suite in CI, tested on real hardware |
| FreeBSD, NetBSD, DragonFly BSD | Xorg and Xvfb build in CI. CI runs native unit tests and the Python protocol tests on Xvfb. |
| OpenBSD | Xvfb builds in CI and runs the Python protocol tests. |

macOS and Windows, which XLibre supports, are not supported.

## Building

XPrism uses Meson and has the same dependencies as XLibre. The
[XLibre build instructions](https://github.com/X11Libre/xserver/wiki/Building-XLibre)
list the packages for common distributions.

```sh
git clone https://github.com/XPrismOrg/xserver.git
cd xserver
meson setup build -Dxvfb=true
ninja -C build
(cd wx11 && cargo build --release)   # WX11, optional: Rust and libxkbcommon
```

Run the test suite with:

```sh
meson test -C build
```

Commonly used options are `-Dxorg=true` (the hardware server),
`-Dxephyr=true` (a nested server) and `-Dxns_listen=enabled` (the launcher
helper). See [meson_options.txt](meson_options.txt) for the full list.

Use `-Dxsixel=true` to build [Xsixel](hw/xsixel/README.md) for SIXEL terminals.

## Trying it out

Namespaces are configured in a file. This one defines a namespace called
`sandbox` whose clients may read the session clipboard:

```
auth MIT-MAGIC-COOKIE-1 11111111111111111111111111111111
namespace sandbox
  auth MIT-MAGIC-COOKIE-1 22222222222222222222222222222222
  grant clipboard.read
```

Start a virtual server with it:

```sh
./build/hw/vfb/Xvfb :5 -namespace ns.conf
```

Clients that authenticate with the second cookie run in `sandbox`. They can
paste from the session clipboard but cannot access anything else, and the
server log lists each capability they were refused. Add `-capmode audit`
to let them through and only log what they would need, or run
[xprism-permission-agent](utils/xprism-permission-agent/README.md) to be
asked. For running real
applications in a sandbox, see the bubblewrap example in
[utils/xns-listen](utils/xns-listen/README.md).

### A desktop session

XPrism's `Xorg` runs any X11 desktop. For example, Xfce on the second
virtual terminal:

```sh
xinit /usr/bin/startxfce4 -- /usr/local/bin/Xorg :1 vt2
```

### Wayland applications

[WX11](wx11/README.md) shows Wayland applications as X windows, with
their own cursors and window controls:

```sh
wx11/target/release/wx11 &        # prints WAYLAND_DISPLAY=wayland-N
WAYLAND_DISPLAY=wayland-N foot     # the name it printed
```

### NVIDIA as a render GPU

With an integrated GPU driving the displays, an application renders on
the NVIDIA GPU with NVIDIA's offload variables (NixOS's `nvidia-offload`
sets them); Vulkan picks the GPU the same way:

```sh
__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia glxinfo -B
```


## Status

The current version is **26.12.2027**.

Every push is built and tested in CI. On Linux this is the full test
suite: XPrism's own tests,
piglit, the X Test Suite, and display tests on a virtual KMS device. The whole suite, but for piglit and the X Test
Suite, also runs under AddressSanitizer, LeakSanitizer and UndefinedBehaviorSanitizer,
followed by a few minutes of [protocol fuzzing](test/fuzz/README.md). The
BSD jobs run the protocol tests on Xvfb. Every security check has a test, which
is shown to fail when the check is removed.

The display paths have been tried on real hardware: a desktop with an
AMD Renoir GPU and a FreeSync monitor, and a laptop with an AMD integrated GPU driving
the panel and an NVIDIA GPU rendering through PRIME. Mode changes, VRR,
VT switching, Wayland applications through WX11, and an Xfce desktop all worked; the results were checked
against the kernel's own display state. The test suite
also passes with glamor on both GPUs. NVIDIA's OpenGL over DRI3, with
the frames read back pixel for pixel, works with drivers 595 and 620, as
the X screen's GPU and as an offload GPU (an RTX 3060 behind an AMD iGPU,
an RTX 4050 laptop GPU behind an AMD 660M); so does NVIDIA's proprietary
X driver as the opt-in.

The protocol XPrism extends, X-NAMESPACE 1.2, may still change, and
its changes keep compatibility.

## Documentation

- [doc/capabilities.md](doc/capabilities.md): the capability model
- [doc/Xnamespace.md](doc/Xnamespace.md): namespaces and their configuration
- [doc/Xnamespace-protocol.md](doc/Xnamespace-protocol.md): the X-NAMESPACE extension
- [doc/pal.md](doc/pal.md): the platform abstraction layer
- [doc/troubleshooting.md](doc/troubleshooting.md): problems seen on real desktops and their fixes
- [wx11/README.md](wx11/README.md): WX11, Wayland applications on XPrism
- [XPrism Control](https://github.com/XPrismOrg/xprism-control): the control panel and `xprismctl`
- [CHANGES-FROM-XORG.md](CHANGES-FROM-XORG.md): every difference from the X.Org Server
- [CODE_OVERVIEW.md](CODE_OVERVIEW.md): layout of the source tree

## Contributing

Contributions are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how
to build, test and submit changes, and everyone taking part follows the
[Code of Conduct](CODE_OF_CONDUCT.md). In short:

- Every security check comes with a test, and the test must be shown to
  fail when the check is removed.
- No new OS-specific `#ifdef`s outside the platform abstraction layer. The
  `os-ifdefs` test enforces this.
- Changes to code inherited from XLibre are kept small and self-contained,
  so that merging from upstream stays practical and fixes can be offered
  back.

Questions go to [Discussions](https://github.com/orgs/XPrismOrg/discussions),
security issues to the [private reporting
form](https://github.com/XPrismOrg/xserver/security/advisories/new).

## License

XPrism is distributed under the MIT/X11 license, as are the X.Org Server
and XLibre. XPrism's own work is Copyright © 2026 Nexoniarz and XPrismOrg. See
[COPYING](COPYING) for the full terms and copyright notices.

X Window System is a trademark of The Open Group.
