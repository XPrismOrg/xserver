# XPrism compared to the X.Org Server

This file lists everything XPrism adds, changes or removes compared to
the X.Org Server. XPrism is a fork of XLibre, which is itself a fork of
the X.Org Server, so the differences come in two layers:

1. [What XLibre changed](#from-xlibre), which XPrism inherits.
2. [What XPrism changed](#xprism) on top of XLibre: new features, fixes
   to inherited code, and removed parts.

XPrism keeps the X11 protocol, the Xorg driver ABI of XLibre and its
configuration files. Applications, window managers, drivers and
`xorg.conf` files that work with XLibre work with XPrism, apart from the
[removed parts](#removed).

Commit hashes refer to this repository.

## Contents

- [From XLibre](#from-xlibre)
- [XPrism](#xprism)
  - [Security](#security)
  - [Built-in compositor](#built-in-compositor)
  - [Colour management and HDR](#colour-management-and-hdr)
  - [Display](#display)
  - [Wayland applications (WX11)](#wayland-applications-wx11)
  - [Xvfb, glamor and Present](#xvfb-glamor-and-present)
  - [Platform abstraction layer](#platform-abstraction-layer)
  - [New protocol extensions](#new-protocol-extensions)
  - [New command-line options](#new-command-line-options)
  - [New driver options](#new-driver-options)
  - [New build options](#new-build-options)
  - [Environment variables](#environment-variables)
  - [New tools](#new-tools)
  - [Removed](#removed)
  - [Fixes to inherited code](#fixes-to-inherited-code)
  - [Platforms, testing and releases](#platforms-testing-and-releases)

## From XLibre

XLibre forked the X.Org Server in June 2025. At the point XPrism forked
it (October 2026), XLibre listed these differences from the X.Org Server:

- everything from the X.Org Server, including its unreleased features;
- TearFree modesetting by default, and optional atomic modesetting;
- support for the NVIDIA drivers 340, 390, 470, 570 and newer, with the
  proprietary driver detected automatically (from 25.0.0.16; XPrism
  loads it only with IgnoreABI, see Display below);
- the Xnamespace extension, which separates X clients into namespaces;
- seat management through seatd as well as systemd-logind;
- Xfbdev, the generic framebuffer X server for Linux (kdrive);
- CI builds for several BSDs, Linux, macOS and Windows.

See [XLibre](https://github.com/X11Libre/xserver) for the details of
these and of XLibre's own fixes and cleanups.

## XPrism

### Security

X11 lets any client read the screen, read keystrokes and send input to
other applications. XPrism keeps these abilities but decides per client
who holds them.

**Namespaces** (built on XLibre's Xnamespace,
[doc/Xnamespace.md](doc/Xnamespace.md)): a client in a namespace has its
own clipboard and cannot see or reach the windows, input or screen
contents of other namespaces. XPrism adds:

- **Launcher-assigned identity.** A sandbox launcher hands the server a
  listening socket bound to a namespace and an application ID (c5a6848e4,
  50b478a24). Clients connecting through it are placed there before their
  first request and cannot choose another identity. The launcher can also
  set a capability ceiling for the socket (53c76dc99).
- **Peer identity at connect time.** Each client's uid, gid and pid are
  read once, when it connects, and kept (3c67d6393).
- **Runtime management.** The X-NAMESPACE extension (below) creates and
  deletes namespaces, manages their auth tokens, listeners and grants,
  and reports which namespace and application a client belongs to.
- **Clipboard across namespaces.** Grants open the session clipboard to a
  namespace (69170655c), including large transfers with INCR (9e66c697a).
- **Flatpak.** `classify flatpak` in the configuration gives each Flatpak
  application a transient namespace of its own, recognised by its cgroup
  (8072a7c2e). The cgroup only ever moves a client out of the root
  namespace, never into it.
- Auth cookies are no longer printed at startup (44f5997cd).

**Capabilities** ([doc/capabilities.md](doc/capabilities.md)): twelve
permissions, each checked where the protocol performs the action:

| Capability | Covers |
|---|---|
| `capture.screen` | Reading the root window |
| `capture.window` | Reading other clients' windows and pixmaps |
| `input.inject` | XTEST |
| `input.monitor` | Raw input events, RECORD, keyboard grabs, `QueryKeymap` without the focus |
| `input.virtual_seat` | Creating input devices (master pointers and keyboards) |
| `window.enumerate` | Listing other clients' windows (`QueryTree`) |
| `window.inspect` | Attributes, geometry and properties of other clients' windows |
| `window.manage` | Reparenting, save sets, redirection of other clients' windows |
| `clipboard.read` | Pasting from the session's selections |
| `clipboard.write` | Owning the session's selections |
| `display.configure` | RandR changes |
| `compositor.legacy` | Taking over from the built-in compositor |

- Granted per namespace, limited per launcher socket, changeable at run
  time (ba07c6f5a, 53c76dc99).
- Enforced by default (eebaf5093). `-capmode audit` only logs what would
  be refused; `-capmode off` disables the checks.
- **Permission prompts.** A permission agent can be asked when a client
  needs a capability it lacks, and can allow or deny it once or for as
  long as the application runs (abcce8b75, 1ddefd439).
- **Scoped automation.** A namespace may inject input into one
  application only, through a seat of its own that the server creates and
  removes (22d8804db).
- **Keyboard and focus rules.** The keyboard and held modifiers belong to
  the focused client (3799ff1ef, dd1f80103); which window has the focus
  is hidden from confined clients (f5fbdb5e9); the active client may warp
  the pointer and receive raw events (6f9937680); a confined client's
  input seats are removed with it (bf67d54f7).
- **Reading inferiors.** Reading one's own window together with another
  client's window inside it needs `capture.window` (e085a338a).
- **Legacy access is logged.** Every client with unrestricted access is
  logged when it connects, and so is a server running without any policy
  (3a47aa018).
- **Extension audit.** Every built-in extension was reviewed for confined
  clients. Unreviewed extensions (driver extensions, new ones) are hidden
  from them unless the namespace allows them with `allow-extension`
  (82b387da6).
- **RandR write access.** RandR looks up the objects a request changes
  with write access, so SELinux and other XACE policies see the change as
  a write (a83f3b077).

New namespace configuration keywords: `grant`, `allow-extension`,
`classify` and `inject-into`.

### Built-in compositor

[doc/compositor.md](doc/compositor.md). The server composites windows
itself; no external compositor is needed (c15bf93a2, enabled by default
in e1d76c20c).

- ARGB windows and `_NET_WM_WINDOW_OPACITY` work out of the box.
- The window manager sets per-window opacity, transforms, rounded
  corners, drop shadows and background blur through XPRISM-SCENE
  (89333af57, f293ab694, 61ac59c61); input follows transforms
  (b7c4ba93e).
- Only the changed area is repainted; a restack repaints only the
  overlaps it changes (59d2cd2e4).
- Each output is composed at most once per refresh, each at its own rate
  (816254bfa).
- Fullscreen windows are shown directly, without composition, and can be
  page-flipped by Present (9a9302b65).
- Pending changes are composed before any client reads the screen, so
  `GetImage` and the core protocol give the same results as without a
  compositor; the X Test Suite passes with the compositor on and off
  (cc5082682, cc3fe8e5b).
- External compositors (picom, KWin, Mutter) still work: the built-in
  one hands the screen over and takes it back when they exit.
- Works with Xinerama, each screen composing its own part (5b485f53b).
- `-compositor off` turns it off.

### Colour management and HDR

[doc/color.md](doc/color.md).

- Applications describe their windows' colour space with XPRISM-COLOR
  (5832e34dd): sRGB, Display P3, BT.2020 or custom primaries; sRGB,
  gamma 2.2, linear, PQ or HLG transfer functions; HDR luminance.
- The compositor converts each window for its output, on the GPU with
  glamor (d5fc6c5fd), with gamut and tone mapping.
- Outputs can be sRGB, wide-gamut SDR or HDR (PQ, HLG), one colour space
  per CRTC (98adee191, 8dc9abcd5, b2e75d521). Applications are told when
  an output's space changes (87b9bc20b).
- With glamor, composition happens in linear light in half float
  (d0992bec7).
- The software cursor, hardware cursors and redrawn root tiles are
  converted too (6e1d58bb8, e32150f5d).

### Display

- **Atomic modesetting** in the modesetting driver fixed for turning
  CRTCs and outputs off (0cecf64e4). It was the default from 26.11.01
  (c0f51ac7a) and is off by default again, as upstream, after it made
  video blink on AMD hardware (see doc/troubleshooting.md); Option "HDR"
  turns it on.
- **HDR monitors** detected from their EDID and driven in BT.2020 with
  PQ or HLG (c01208d14), and **wide-gamut SDR monitors** shown in their
  own primaries (d9897eeec). Both are off by default.
- **Extended dynamic range (EDR)** on laptop panels: while a window
  shows HDR or extended sRGB content, the backlight is raised and SDR
  content dimmed by as much, so highlights are brighter and SDR white is
  unchanged (`Option "EDR"`, off by default).
- **Variable refresh rate** reaches the driver again: an XLibre bug
  dropped `_VARIABLE_REFRESH` whenever Xinerama was compiled in but not
  used (32947b997).
- **GPUs the standard way**: a GPU on a modern kernel display driver
  (amdgpu, i915, xe, nvidia) gets no vendor X driver in the automatic
  configuration. modesetting drives its displays, glamor accelerates it
  on the vendor's EGL and GBM, and clients render through DRI3 and
  Present. For NVIDIA that includes OpenGL: glamor on NVIDIA's EGL makes
  glvnd pick NVIDIA's libGLX, which renders over DRI3 and Present as on
  Xwayland, also as a PRIME render offload GPU behind another GPU
  (`__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia`, what
  NixOS's `nvidia-offload` sets). Old GPUs (radeon, nouveau's older
  chipsets, ...) keep their X drivers, and a Device section can still
  name any driver.
- **NVIDIA's proprietary X driver is an opt-in**, for compatibility: it
  loads only with `IgnoreABI` (`Option "IgnoreABI"` in ServerFlags, or
  `-ignoreABI`), and only then does the automatic configuration try it.
  The xorg.conf.d snippets that name it for every NVIDIA GPU
  (`10-nvidia.conf`, `10-nvidia-modules.conf`) are installed only with
  `-Dnvidia_ddx_config=true`.
  It replaces parts of the dispatcher and RandR and adds its own
  extensions (NV-GLX, NV-CONTROL), which namespace checks do not cover.
  Drivers 590 and 595 carry a module built against X.Org at commit
  1bec46dd (ABI 27) and use it for this server's ABI 28; the interfaces
  it uses match that commit (`WindowOptRec`'s `userProps` slot, RENDER's
  `DestroyWindow` and `CloseScreen` wrap chains, `RROutputSetSubpixelOrder`
  returning `Bool`, an `int` count for `DeliverEvents` and
  `TryClientEvents`; before that, 595 corrupted the server's data and
  XFIXES aborted it at startup, XLibre issue #2355). A unit test pins
  these layouts. Tested with 595.71.05 on an RTX 4050 Laptop GPU, as the
  X screen and as a PRIME offload GPU.

### Wayland applications (WX11)

[wx11/README.md](wx11/README.md). WX11 is a separate program that runs
Wayland applications as ordinary X windows, managed by any X11 window
manager (b94a78f6d and following):

- toplevels and popups, with popups kept on screen;
- keyboard and pointer input;
- one output (`wl_output`, `xdg_output`): the X screen;
- clipboard and primary selection between Wayland and X applications,
  including large transfers;
- transparency (ARGB windows);
- one X connection per Wayland application, so XPrism's capabilities
  apply to each; sandboxed applications (`wp_security_context_v1`) are
  placed in a namespace.

### Xvfb, glamor and Present

- Xvfb gives each screen its own CRTCs, sized to the screen (9e8392773),
  and places Xinerama screens side by side (`-origin`, 46a8876e2).
- Xvfb takes an output colour space per screen or per CRTC
  (`-colorspace`, `-crtccolorspace`), and simulates an EDR backlight
  (`-edr`).
- Explicit sync (`PresentPixmapSynced`) with Xvfb and glamor on a render
  node (98cbdf3ca).
- glamor runs Render's convolution filter on the GPU (852f03dc2).

### Platform abstraction layer

[doc/pal.md](doc/pal.md). Operating-system specific code is moved behind
one interface with a backend per OS (d2e378b08): peer credentials,
process command lines (dad5086f0) and sandbox detection are done; session
and device handling have the interface only. A test fails when new
OS-specific `#if`s appear outside the layer.

### New protocol extensions

**X-NAMESPACE 1.2** ([doc/Xnamespace-protocol.md](doc/Xnamespace-protocol.md)),
for clients in a `superpower` namespace:

| Request | Since |
|---|---|
| `QueryVersion`, `ListNamespaces`, `CreateNamespace`, `DeleteNamespace`, `QueryNamespace`, `SetNamespaceFlags` | 1.0 |
| `AddAuthToken`, `RemoveAuthToken`, `ListAuthTokens`, `GetClientNamespace` | 1.0 |
| `AddListener`, `RemoveListener`, `GetClientInfo`, `SetNamespaceGrants` | 1.1 |
| `SetPermissionAgent`, `AnswerPermission`, `SetNamespaceInjectScope`, event `PermissionRequest` | 1.2 |

**XPRISM-SCENE 0.4** ([doc/xprism-scene-protocol.md](doc/xprism-scene-protocol.md)),
for the window manager:

| Request | Since |
|---|---|
| `QueryVersion`, `SetNodeAttributes`, `GetNodeAttributes`, `ClearNodeAttributes` (opacity, transform) | 0.1 |
| `SetNodeDecoration`, `GetNodeDecoration` (rounded corners, shadow) | 0.2 |
| Background blur as a decoration | 0.3 |
| Input follows transforms | 0.4 |

**XPRISM-COLOR 0.3** ([doc/xprism-color-protocol.md](doc/xprism-color-protocol.md)),
for applications:

| Request | Since |
|---|---|
| `QueryVersion`, `SetWindowColorSpace`, `GetWindowColorSpace`, `ClearWindowColorSpace` | 0.1 |
| `GetOutputColorSpace` | 0.2 |
| `SelectOutputInput`, event `OutputColorSpaceNotify` | 0.3 |

### New command-line options

| Option | Server | Meaning |
|---|---|---|
| `-capmode off\|audit\|enforce` | all | Capability checks: none, log only, or enforce (the default) |
| `-compositor on\|off` | all | The built-in compositor |
| `-origin X,Y` | Xvfb | Position of the last `-screen` in the Xinerama layout |
| `-colorspace P[,T[,N]]` | Xvfb | Colour space of the last `-screen`'s output |
| `-crtccolorspace C:P[,T[,N]]` | Xvfb | Colour space of one CRTC |

### New driver options

modesetting driver, with matching output properties to change them at
run time:

| Option | Output property | Meaning |
|---|---|---|
| `HDR` | `HDR` | Drive monitors whose EDID offers HDR in BT.2020 with PQ or HLG |
| `WideGamut` | `WIDE_GAMUT` | Show wide-gamut SDR monitors in their own primaries |

### New build options

| Option | Default | Meaning |
|---|---|---|
| `compositor_default` | `true` | Run the built-in compositor unless `-compositor off` is given |
| `xns_listen` | `auto` | Build `xns-listen` and `xprism-permission-agent` |

### Environment variables

For debugging and measurement; none is needed in normal use.

| Variable | Effect |
|---|---|
| `XPRISM_NO_FRAME_PACING` | Compose as often as clients draw |
| `XPRISM_NO_GPU_COLOR` | Do colour conversion on the CPU even with glamor |
| `XPRISM_NO_LINEAR_COMPOSITION` | Compose in the output's encoding instead of linear light |

### New tools

- [xns-listen](utils/xns-listen/README.md): creates a namespace listener
  socket for a sandbox launcher, for example around bubblewrap (cf3762b23).
- [xprism-permission-agent](utils/xprism-permission-agent/README.md):
  asks the user when an application needs a permission it lacks
  (1ddefd439).

### Removed

Parts that serve hardware or systems no longer in use, or that conflict
with the security model:

| Removed | Commit | Why |
|---|---|---|
| SECURITY extension | 4e83b5c03 | Replaced by namespaces and capabilities |
| Xnest | d53abf457 | Xephyr does the same with full extension support |
| HAL hotplug backend | 752b1edba | Unmaintained, replaced by udev around 2010 |
| AGP GART | e76ee2f5e | Only DRI1 and pre-KMS drivers used it; stubs remain so binary drivers still load |
| APM on Linux | b180667f6 | 32-bit x86 only, replaced by ACPI (which stays) |
| DGA extension | 29ab02e36 | Direct framebuffer and input access bypasses the window system |
| XvMC | aa90b4065 | Superseded by VA-API and VDPAU |
| vgahw module | bad655418 | Only pre-KMS drivers used it |
| int10, x86emu, VBE | 2fde66021 | Ran the video BIOS for pre-KMS drivers; XPrism uses KMS |
| DRI1 | 2cf6ec22f | No kernel driver uses it; superseded by DRI2 and DRI3 |
| XQuartz (macOS), rootless, PseudoramiX | 57d067c47 | XPrism targets Linux and the BSDs |
| XWin (Windows) | ae7d4d6ab | Same |
| macOS and Cygwin support | 12acef80b | Same |

About 132,000 lines are removed in total.

### Fixes to inherited code

Bugs found while building XPrism, in code that comes from XLibre or the
X.Org Server:

| Area | Fix | Commit |
|---|---|---|
| dix | `_VARIABLE_REFRESH` never reached the driver when Xinerama was compiled in but unused, so VRR never turned on | 32947b997 |
| dix | A window being destroyed could keep freed pixmaps | 23f5a30d6 |
| dix | `FakeClientID()` lost the client bits for a zero id | e1a31bd79 |
| dix | The no-owner `SelectionNotify` now names the selection asked for | c0a422a61 |
| Xi | `XIPassiveGrabDevice` byte-swapped the event mask, which must not be swapped | 9132f74dc, 9b166c5a4 |
| RandR | Changes were looked up with read access only | a83f3b077 |
| os | Servers starting at the same time could remove each other's sockets | 717576a42 |
| glamor | Depth-15 pixmaps failed on GLES | 997144932 |
| glamor | A convolved source was downloaded only in part before falling back | d524bc2f3 |
| Xephyr | Crashed or lost its host connection when the host had no GLX | be7276131, 8aedda376 |
| Xvfb | The framebuffer file missed the last drawing (OpenBSD) | 5cd4abfea |
| modesetting | CRTCs and outputs were not turned off with atomic modesetting | 0cecf64e4 |
| modesetting | Window keys registered on GPU screens; probed DRM node recorded too late | 1c764c5b9, c0e07589e |
| xfree86 | GPU hotplug: platform device slots, PCI scan, `CreateScreenResources` check, failed PreInit | 38dcfcf47, 0a7b5a480, d85dd8d96, 2a6d4e01d, d94d04863 |
| xfree86 | `ServerLayout` options, `OutputClass` `HotplugDriver`, empty `-configdir` | e72d90b93, 9b6e980db, 7fd772a77, 4384a2760 |
| man pages | Markup, typos and module path | 4955f953b, ca240aea1 |
| tests | A crashed unit test was reported as passing | 8cd96d573 |

### Platforms, testing and releases

- **Platforms:** Linux, FreeBSD, OpenBSD, NetBSD and DragonFly BSD.
  macOS and Windows are no longer supported.
- **CI:** every push builds and tests on Linux (the full suite, with the
  compositor on and off, including piglit, the X Test Suite and a
  virtual KMS device) and on the four BSDs (unit tests and the Python
  test suite).
- **Tests:** every security check has a test that is shown to fail when
  the check is removed. The Python suite also passes with glamor on AMD
  and NVIDIA GPUs. The display paths were checked on real AMD hardware
  (a desktop monitor and a laptop panel), with an NVIDIA GPU rendering
  through PRIME on the laptop.
- **Versions** are `YY.MM.NN`, the NNth release of the month, with `.PP`
  for patch releases. The first release is 26.11.01.
- **Packaging:** an Arch Linux package, `xprism-xserver`
  (`.github/arch`).
- **Project:** a [Code of Conduct](CODE_OF_CONDUCT.md) and a
  [contributing guide](CONTRIBUTING.md).
