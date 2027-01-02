# WX11

Wayland applications as X11 windows on XPrism. WX11 is a Wayland
compositor whose only backend is the X server: each `xdg_toplevel`
becomes a real X window that any X11 window manager manages. It runs as a separate process,
comparable to XWayland in reverse, and is built on [Smithay](https://github.com/Smithay/smithay).

It needs a Rust toolchain and libxkbcommon (linked; on distributions that
split packages, the development package):

```
cargo build --release
DISPLAY=:0 target/release/wx11            # prints WAYLAND_DISPLAY=wx11-N
WAYLAND_DISPLAY=wx11-N some-wayland-app
```

Options: `--display DISPLAY` (default `$DISPLAY`), `--socket NAME` (in
`$XDG_RUNTIME_DIR`, default the first free `wx11-N`), `--sandbox-display
DISPLAY` (see below).

The socket is not called `wayland-N`, because many programs look for
`wayland-0` even when `WAYLAND_DISPLAY` is not set: toolkits would leave X11,
and tools such as fastfetch would report a Wayland session. Give the name
only to the applications that need Wayland.

## Security

Each Wayland client gets an **X connection of its own**, which creates and
draws its windows (with `_NET_WM_PID` set to the client's process). XPrism
therefore sees every Wayland application as a separate client: its
capability checks, permission prompts and audit log apply per application,
not to WX11 as a whole. When a client disconnects, its X connection closes
and X removes everything it had.

Sandboxes (Flatpak and others) register a listener with
`wp_security_context_v1`. Clients that come through one connect to
`--sandbox-display` instead, typically an XPrism namespace socket:

```
xns-listen -n sandboxed --create --app-id org.example.App $XDG_RUNTIME_DIR/xprism-sandbox &
wx11 --sandbox-display $XDG_RUNTIME_DIR/xprism-sandbox
```

so XPrism confines them as it confines sandboxed X11 applications. The
socket is used with the session's credentials (`XAUTHORITY`); it decides
the namespace. Without `--sandbox-display` such clients get an ordinary
connection, and WX11 says so. Sandboxed clients cannot create security
contexts themselves. Their copy and paste go through their own X
connection too, so the namespace's `clipboard.read` and `clipboard.write`
grants decide whether they reach the session's clipboard. Wayland clients
would normally paste from each other directly; before an application of
another sandbox gets the focus, WX11 takes a copy of the selection and
offers it itself, so that the same grants apply (up to 32 types of 64 MiB).
Drag and drop is not limited: the user moves the data.

With `--sandbox-per-app` every sandboxed application gets a namespace of
its own instead, so sandboxes are also kept apart from each other. WX11
runs [`xns-listen`](../utils/xns-listen/README.md) for each (from `PATH`,
or `WX11_XNS_LISTEN`); the namespaces last as long as WX11. Their grants,
the same for all, come from `--sandbox-grant`:

```
wx11 --sandbox-per-app --sandbox-grant clipboard.read
```

## What works

- `wl_compositor`, `wl_shm` and `xdg_shell` toplevels: one X window
  each, sized to the buffer, with the title as `_NET_WM_NAME` (UTF-8) and
  `WM_NAME` (Latin-1), and the app id as `WM_CLASS`
- the window manager resizing (a configure with the new size) and closing
  (`WM_DELETE_WINDOW` becomes `xdg_toplevel.close`)
- applications that draw their own title bar and shadow: sizes count from
  the window itself (`xdg_surface.set_window_geometry`), and the shadow is
  told to window managers that know `_GTK_FRAME_EXTENTS`; for others it is
  cut off. Clicks on it go to what is under it (the input regions are the
  window's input shape)
- who draws the title bar (`xdg-decoration` and KDE's
  `server-decoration`): the window manager, unless the application asks for
  its own (`_MOTIF_WM_HINTS`)
- the smallest and largest size (`WM_NORMAL_HINTS`), and windows that keep
  to sizes of their own, such as terminals: the X window follows once the
  user is done resizing
- what the application asks of the window manager: maximize, fullscreen
  and minimize (`_NET_WM_STATE`, `WM_CHANGE_STATE`), moving and resizing
  by its own title bar and edges (`_NET_WM_MOVERESIZE`), dialogs above
  their parent (`WM_TRANSIENT_FOR`), and later app id changes
- the application's own cursors, including a hidden one
- frame callbacks
- input: the keyboard (with the X server's layout, from
  `_XKB_RULES_NAMES`) follows the X focus; pointer motion, enter and
  leave, buttons and the wheel go to the toplevel under the pointer. The X
  server has already decided who gets the input (including XPrism's
  capability checks). A touchscreen exposed through XInput 2.2 also
  provides Wayland touch contacts, including simultaneous contacts and
  surface-local positions. Clients that only bind the pointer keep X11's
  touch-to-click emulation. The XPrism touchscreen path has been verified
  on physical hardware. WX11's Xorg tests cover multitouch, pointer
  emulation and touchscreen reconnects
- pointer lock and confinement with relative motion, for games
  (`zwp_pointer_constraints_v1`, `zwp_relative_pointer_v1`). A lock is an
  XInput 2 grab on the client's own connection: the X server sends the raw
  mouse motion to the grab's owner only. Both need the window to have the
  keyboard focus and end when it loses it, so a window manager's shortcuts
  always get you out. Confining is to the whole window, also if the client
  names a smaller region
- scaling, for high resolution screens (`wp_fractional_scale_v1`,
  `wp_viewporter`, `wl_output.scale`): WX11 takes the desktop's `Xft.dpi`
  (144 is 1.5, in steps of a quarter) and follows it when it changes, or
  `--scale N` (0.5 to 8). Clients that know fractional scales draw the
  window's own pixels and stay sharp; others draw at the next whole scale
  (or at 1) and WX11 resizes their picture. There is one scale for the
  whole X screen, as X has one `Xft.dpi`
- input methods, for Chinese, Japanese, Korean and whatever else takes more
  than a key for each character (`zwp_text_input_v3`): WX11 speaks XIM, the
  X input method protocol, with fcitx5, ibus and others. While a text field
  is active, the client's keys go to the input method over the client's own
  X connection; composed text is shown by the client if the input method
  offers that (on-the-spot), and the candidates appear below the cursor.
  Password fields do not use it. `XMODIFIERS=@im=NAME` chooses one, else it
  is the one that runs. In an XPrism namespace an application only has an
  input method that runs in the same one
- idle inhibit, for video players (`zwp_idle_inhibit_manager_v1`): the
  client's X connection holds off the X server's screen saver and DPMS
  while its window is there. Desktops that blank or lock the screen by a
  timer of their own have to respect that
- popups (menus, tooltips) as override-redirect windows placed by their
  positioner; a grabbing popup gets the keyboard and an X pointer grab,
  and a click outside it closes it; popups are kept on the screen as far
  as the client allows (flip, slide, resize)
- the clipboard and the primary selection both ways, in any type: a
  Wayland copy or selection owns X's CLIPBOARD or PRIMARY and offers its
  MIME types as X targets (image/png, text/html, ...; text also as
  UTF8_STRING, TEXT and STRING in Latin-1), and an X copy is offered to
  the Wayland client with the keyboard in the types its TARGETS name
  (`wl_data_device`, `zwp_primary_selection_v1`). Large transfers go in
  chunks (INCR) both ways. Transfers never block
  WX11: a paste is written as the client reads it, and a transfer that
  makes no progress for 10 seconds (a client that never reads its paste,
  or never finishes writing its copy) is given up, the X client's paste
  then refused
- one `wl_output` (and `xdg_output`): the X screen, with its size in
  pixels and millimetres; every window is said to be on it. Some clients,
  such as foot, do not start without an output
- transparency: an `argb8888` buffer gets a 32-bit ARGB window, which a
  compositing manager blends
- subsurfaces (video, embedded views, decorations): drawn into their
  toplevel's or popup's window at their places, in their stacking order,
  synchronized ones with their parent's commit and desynchronized ones on
  their own; clipped to the parent's size, or to the window geometry if the
  application sets one (a title bar may be beside the surface). The pointer goes to the
  subsurface under it (its input region respected)
- drag and drop from X clients into Wayland clients (XDND 5): every
  window is an XDND target; the drag is shown to the Wayland client under
  the pointer with the X source's types (text, text/uri-list for files,
  ...), and a drop it takes is fetched from the source and answered with
  XdndFinished (a copy)
- drag and drop from Wayland clients into X clients: while a Wayland
  client's drag is over another X client's window that takes drops
  (XdndAware), WX11 is the XDND source from the dragging client's
  connection, offering its MIME types (text also as UTF8_STRING, STRING
  and TEXT); a drop there is fetched from the Wayland client, and the
  client is told `dnd_drop_performed` and `dnd_finished` (or `cancelled`
  if the window refuses it). Drags also move between the windows of
  different Wayland clients
- windows X lost while covered (no compositor) are repainted on Expose

Buffers:

- shm buffers are copied into the window with `PutImage`
- dma-buf buffers (`zwp_linux_dmabuf_v1`, xrgb8888 and argb8888) without a
  copy, when the X server has DRI3 1.2 and Present 1.2 (glamor on a GPU):
  WX11 offers the modifiers the X server takes, each buffer becomes a
  pixmap once (`PixmapFromBuffers`), `PresentPixmap` shows it, and the
  buffer goes back to the client when the X server is done with it
  (`PresentIdleNotify`). A buffer the X server cannot take is refused at
  creation. Under subsurfaces, in popups, and in a sandboxed client whose
  display has no DRI3, a dma-buf is read back and copied like shm.
  Zero-copy has been verified with linear buffers on AMD. On NVIDIA,
  clients obtain supported modifiers from GBM.

## Tests

`test/pyxtest/test_wx11.py` runs `wx11` against the test server, with
`wx11-test-client` (in `src/bin/`) as the Wayland client. It is skipped
unless `cargo build` has been run here (or `WX11_DIR` names the target
directory).

For `TestTouchscreen`, use `--server-type=xorg` with an XPrism build that
includes the inputtest driver. Set `WX11_TOUCH_MODULE_PATH` to the
comma-separated module directories for inputtest and a compatible dummy
video driver. The tests start a separate Xorg server with a dummy screen
and inject contacts through inputtest's socket.
