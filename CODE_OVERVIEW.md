# Overview of the XPrism Server Source Code Structure

The XPrism server (a fork of the XLibre server) is a modular codebase that
implements an X Window System (X11) server. It's written in C, and supports a wide variety of platforms, hardware
configurations, and extensions.

The codebase is organized into:
 - OS abstractions,
 - core components (device-independent and machine-independent code),
 - extensions,
 - hardware drivers and servers (device-dependant code), and
 - supporting utilities.

The Meson build system orchestrates compilation, handling dependencies,
conditional builds, and configuration options.

## Key Principles of the Codebase

**Modularity**: Code is split into libraries (e.g., `libxserver_*`) that are
linked into different server binaries (`Xorg`, `Xvfb`, `Xephyr`, and `Xsixel`).

**Platform Independence**: Device Independent X (DIX) and Machine Independent
(MI) layers abstract hardware and OS differences.

**Extensions**: Many features (e.g., `RandR`, `Composite`) are implemented as
loadable extensions. These can depend on one another, and many rely on
`Render` (`Xext/render/`) for drawing.

**Build Flexibility**: Meson options allow enabling/disabling features, servers,
and extensions, with auto-detection for many.

## Diagram of XPrism

```text
Clients
  │  X11 protocol
  ▼
os/                         Connections, authorization, I/O
  │                         os/pal/ provides client identity and process data
  ▼
dix/ + Xext/                Requests, events, windows, resources, extensions
  │
  ▼
mi/ + fb/ + glamor/         Drawing, framebuffers, acceleration
  │
  ▼
hw/                         Xorg, Xvfb, Xephyr, Xsixel
```

WX11 accepts Wayland requests and connects to the server as an X11 client.

## Top-Level Directory Layout

The source tree is organized by functional areas. Below is an *introductory*
summary of each directory; this is a starting point, not a comprehensive
explanation.

### Core

- **config/**: Server configuration handling  
    Handles input-device discovery and hotplug through backends such as
    udev and wscons. Xorg configuration parsing lives in
    `hw/xfree86/parser/`.

- **dix/**: Device Independent X (DIX) - Core server logic  
    Orchestrates protocol dispatching, event handling, resource management,
    and window operations through files like `dispatch.c` and `main.c`. It
    serves as the central hub, interconnecting with all extensions (which
    register here via `extension.c`) and the MI layer (mi/ for generic
    implementations). Depends on protocols from xorgproto for request routing.
    Key components include: Request handlers, property system, colormap
    management, etc.

- **hw/**: Device Dependant X (DDX) - Hardware-specific code and servers  
    Hardware-dependent drivers and server variants, including subdirectories
    like `xfree86/` (the main DDX, Xorg), `kdrive/` (includes Xephyr),
    `vfb/` (Xvfb), and `xsixel/` (Xsixel). These link the server libraries
    into executables. The tree includes the Xorg modesetting module under
    `hw/xfree86/drivers/video/modesetting/`. Drivers such as
    `xf86-input-libinput` are built separately.

- **include/**: Global headers and configuration  
    Global headers and generated configs (like `dix-config.h`), defining core
    structures (e.g., `dixstruct.h`) and macros (e.g., `misc.h`) used across
    the codebase. This directory interconnects with nearly every component as
    an inclusion base, supporting platform independence by abstracting types
    and configs for DIX, MI, and extensions.

- **fb/**: Framebuffer abstraction  
    A software framebuffer abstraction that implements generic rendering
    primitives (e.g., `fbpict.c` for pictures) as a fallback when hardware
    acceleration is unavailable. It interconnects closely with the MI layer
    (mi/ for drawing ops) and Render extension (render/ for accelerated
    paths). Depends on pixman for pixel manipulation.

- **mi/**: Machine Independent (MI) - Generic implementations  
    The Machine Independent layer offers generic, non-hardware-specific
    implementations for drawing, window management, and graphics contexts
    via files like `miwindow.c` and `migc.c`. It acts as a fallback interconnect
    between DIX (for protocol handling) and FB (for rendering), extended via
    miext/ for specialized MI features like damage tracking.

- **os/**: OS abstraction layer  
    The OS layer manages I/O, sockets, signals,
    timers, and authentication (e.g., `connection.c` and `xdmcp.c` if enabled).
    It interconnects as the foundational bridge for all upper layers, supporting
    DIX events and extensions via polling (`ospoll.c`). Optionally depends on
    SHA1 providers for authentication and dbus for systemd integration.

- **os/pal/**: Platform abstraction layer
    Provides peer credentials and process information. See
    [the platform layer documentation](doc/pal.md) for backend selection
    and the Xorg session and device paths.

- **wx11/**: Wayland-to-X11 bridge
    Runs Wayland clients in X windows, including forwarding XInput
    multitouch to Wayland clients. See the [WX11 README](wx11/README.md).

### Rendering Acceleration

- **exa/**: EXA acceleration  
    EXA provides an older framework for 2D hardware acceleration, handling
    operations like rendering and glyphs through e.g., `exa_render.c`. It
    provides a fallback to Glamor. It interconnects with the Render extension
    for primitives. Primarily used in Xorg or Xephyr builds. Depends on
    pixman.

- **glamor/**: Glamor acceleration  
    Enables OpenGL-based 2D acceleration as a modern replacement for EXA, with
    core logic in `glamor_render.c` for efficient drawing and XV support. It
    interconnects with the Render extension for primitives and GLX for OpenGL.
    Depends on epoxy and gbm for hardware access.

### Extensions

- **Xext/composite/**: Composite extension
    Supports window redirection and compositing effects (e.g., transparency)
    via files like `compwindow.c`. It interconnects with Render (for drawing)
    and Damage (for efficiency).

- **Xext/damage/**: Damage extension
    Tracks damaged screen regions for optimized redraws, implemented in
    `damageext.c`. It interconnects with miext/damage/ for MI-level tracking
    and Composite for effects. Depends on damageproto.

- **Xext/doublebuffer/**: Double Buffer Extension (DBE)
    Provides double-buffering to minimize flicker in drawing operations, with
    `midbe.c` offering MI support. It interconnects as a simple extension to DIX
    for protocol handling, and optionally integrats with Render for buffered
    primitives.

- **Xext/dri3/**: Direct Rendering Infrastructure 3 (DRI3) extension
    Facilitates modern buffer sharing for direct rendering, handled in e.g.,
    `dri3_request.c`. It interconnects with GLX for OpenGL and hw/xfree86/dri/
    for hardware. Depends on libdrm and xshmfence.

- **Xext/glx/**: OpenGL Extension to X (GLX)
    Extends X for OpenGL applications, dispatching commands via `glxcmds.c`.
    It interconnects with Glamor/DRI for acceleration and Render for 2D ops.

- **miext/**: MI Extensions  
    Contains Machine Independent extensions for specialized features like:
     - `damage` (MI damage tracking)
     - `shadow` (shadow framebuffer)
     - `sync` (fence synchronization)
    Supplies helpers to core MI and extensions such as Damage.

- **Xext/present/**: Present extension
    Manages vsync and buffer flipping for smooth graphics, via e.g.,
    `present_vblank.c`. It interconnects with DRI for hardware sync and RandR
    for screen ops. A modern alternative to Xv. Depends on presentproto.

- **Xext/panoramiX/**: Xinerama extension
    Provides a combined desktop across X screens.

- **Xext/randr/**: Resize and Rotate (RandR) extension
    RandR handles dynamic screen resizing, rotation, and multi-monitor configs
    via files like `rrtransform.c` and `rrcrtc.c`. It interconnects with
    hw/xfree86/modes/ for hardware modesetting and Render for drawing. Depends
    on randrproto.

- **Xext/record/**: Record extension
    Captures protocol streams for testing or debugging, via `record.c`. It
    interconnects with DIX for request interception. Depends on recordproto.

- **Xext/render/**: Render extension
    Accelerates 2D operations like glyphs and gradients via files like
    `render.c` and `picture.c`. As a central extension, it interconnects with
    Composite/Damage for effects, Glamor/EXA for acceleration, and FB for
    fallback. Depends on pixman.

- **Xext/**: Core X extensions
    Bundles core extensions like SHM (`shm.c`), Sync (`sync.c`), BigRequests
    (`bigreq.c`), VidMode (`vidmode.c`), Xinerama (`panoramiX.c`), and others.
    It interconnects broadly with DIX for base protocol enhancements and miext/
    for MI support. namespace/ (Xnamespace) adds client isolation; XPrism's capability
    layer in `dix/capability.c` builds on it (see `doc/capabilities.md`).

- **Xext/xfixes/**: X Fixes extension
    Protocol fixes and enhancements, like cursor confinement via `cursor.c`.
    It interconnects with XInput for input tweaks and Render for drawing.
    Depends on fixesproto.

- **Xext/xinput/**: X Input extension
    Manages advanced input devices, touch, and gestures, e.g. through
    `xiquerydevice.c`. The DIX layer draws touchscreen feedback in
    `dix/touchfeedback.c`. Input handling connects with config/ for hotplugging and
    XKB for keyboard integration.

- **Xext/xkeyboard/**: X Keyboard (XKB) extension
    Oversees keyboard layouts, mappings, and actions, e.g. in `xkbActions.c`
    and `xkbEvents.c`. It interconnects with `Xext/xinput/` for input devices and config/
    for rules loading. Depends on kbproto.

### Documentation and Tests

- **doc/**: Documentation
- **man/**: Manual pages for the server and tools
- **test/**: Unit/integration tests

### Other Files

- **meson.build** and **meson_options.txt** provide build process and
  configuration.

- **include/dix-config.h** is generated as part of the build process.

## Key Information for Working on the Code

- **Entry Point**: Server starts in `dix/main.c` (Dispatch loop).
  Extensions load via `dix/extension.c`.

- **Important Headers**: `include/dix-config.h` (config macros),
  `dix/dispatch.h` (request handlers), `os/osdep.h` (OS funcs).

- **X11 Protocol**: Read the `xorgproto` docs. Core is in DIX,
  extensions add opcodes.

- **Resources**: Read `doc/` output. Read Xorg docs at
  [the X.Org documentation](https://www.x.org/wiki/). Check GitHub issues
  and discussions.

- **Modules**: Drivers and extensions load dynamically from
  `module_dir` (default: lib/xorg/modules).

- **Debugging**: Use `-verbose` and `-logverbose` server flags for detailed
  output and logging. Enable libunwind for better backtraces. Enable
  AddressSanitizer in your build. Use tools like gdb, valgrind, perf, etc. 
  
  Use Xephyr for isolated testing in a nested X11 window.
  
  For debugging on real hardware, you need functional input devices
  (keyboard/mouse) to interact with the server or switch back to a text console
  (VT). Input is provided by separate driver modules (e.g., by
  [xf86-input-libinput](https://github.com/X11Libre/xf86-input-libinput) for
  modern devices via libinput), which need to be "installed" with your
  development build.
  
  For example, for `xf86-input-libinput` place `libinput_drv.so` in
  `your_prefix/lib64/xorg/modules/xlibre-25/input` (you can copy this from your
  installed X server's `usr/lib/` directory as long as it is ABI-compatible) and place
  `80-libinput.conf` in `your_prefix/share/X11/xorg.conf.d/`.
  
  For gdb debugging, it is highly recommended to use SSH from another machine or
  a serial terminal to avoid input lockup during breakpoints, which prevents
  local VT switching and could freeze your session.

- **Contributing and Community Interaction**: See the `CONTRIBUTING.md` and
  `README.md` files for additional information.
