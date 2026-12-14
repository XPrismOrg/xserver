# Troubleshooting

Problems seen while running XPrism as a daily desktop, what caused them,
and how to fix them. Each entry says which version fixed it, if one did.

To read the server log: `/var/log/Xorg.0.log`, `/var/log/X.0.log` (NixOS
with LightDM) or `~/.local/share/xorg/Xorg.0.log` (rootless). It is
usually readable by root only:

```sh
sudo grep -E '\(EE\)|\(WW\)' /var/log/X.0.log
```

## Videos blink: an old or black frame for a moment

**Seen:** while a video plays in a browser (YouTube, Reddit), the
picture sometimes shows an older frame, or black, for a few
milliseconds, then goes on normally. AMD Renoir iGPU (amdgpu),
modesetting, Xfce with xfwm4 compositing, 240 Hz monitor.

**Cause:** atomic modesetting. XPrism 26.11.01 and 26.11.02 used it by
default; with the legacy interface the blinking stops. The log of an
affected server says `Atomic modesetting enabled`. The exact fault in
the atomic page flip path is not found yet.

**Fix:** releases after 26.11.02 use the legacy interface again unless
`Option "Atomic" "true"` is set, as upstream
does. On 26.11.01 and 26.11.02, turn it off in the Device section:

```
Section "Device"
    Identifier "gpu"
    Driver "modesetting"
    Option "Atomic" "false"
EndSection
```

Restart the display manager afterwards (see below) and check that the
log says `Atomic modesetting disabled`.

**Ruled out on the way**, in case your blinking has another cause:
FreeSync (no window had `_VARIABLE_REFRESH`), xfwm4's vblank mode
(`xpresent` instead of `auto` changed nothing), and the browser's hardware
video decoding (software decoding blinked too).

## A configuration change has no effect after logging out

**Seen:** after changing the X configuration (on NixOS: `nixos-rebuild
switch`), logging out and in again still runs the old configuration.

**Cause:** the display manager (LightDM, SDDM, GDM) starts the X server
with the command line and configuration file it read when it started
itself. A new session reuses them.

**Fix:** restart the display manager (this ends your session) or reboot:

```sh
sudo systemctl restart display-manager
```

## Black screen at startup with an NVIDIA card

**Seen:** the server aborts at startup with an assertion in
`dixRegisterScreenPrivateKey`, called from `XFixesExtensionInit`; the
desktop stays black. NVIDIA driver 595 with its proprietary X driver
(`nvidia_drv.so`).

**Cause:** the proprietary X driver is built for X.Org's ABI and its
screen structures; in XPrism it corrupted the screen privates.

**Fix:** since 26.11.02 XPrism does not load NVIDIA's X driver unless
`Option "IgnoreABI"` is set; with it, the 590 and newer drivers work. The recommended setup does not need it: modesetting
drives the displays and glamor accelerates them, and NVIDIA's OpenGL
works over DRI3 and Present, including PRIME offload
(`__NV_PRIME_RENDER_OFFLOAD=1`, `nvidia-offload` on NixOS). On NixOS,
list NVIDIA in `services.xserver.externallyConfiguredDrivers` so that no
X driver is expected for it.

## No picture after adding a GPU

**Seen:** after adding a graphics card, the server starts but the
monitor stays dark, or the server drives the wrong card.

**Cause:** a fixed `BusID` in the configuration. Adding a card can
renumber the PCI buses, so the old BusID now names another card,
possibly one without a monitor.

**Fix:** check the addresses with `lspci -D | grep -E 'VGA|Display'` and
update the BusID (`PCI:bus:device:function`, decimal: `08:00.0` is
`PCI:8:0:0`), or leave the BusID out if only one card has monitors.

## Un-maximizing a fullscreen window crashed the server

**Seen:** a window shown by direct scanout (fullscreen, nothing above
it), when shrunk or un-maximized, took the server down.

**Fix:** fixed in 26.11.02 (b64bb71fd).

## GLX compositors fail with a GLX BadAlloc

**Seen:** xfwm4's compositor with GLX vsync exits at once, and GLX
compositors such as picom's `glx` backend cannot start: `BadAlloc` for
`request_code 138 (GLX)`, `minor_code 31` (`glXCreateWindow`) or `22`
(`glXCreatePixmap`). Seen on Xvfb; Xorg uses the same code.

**Cause:** since Mesa 24.1 the server's side of GLX is a stub that makes
no DRI drawables, as clients render directly. From 26.12.01 XPrism took
that as running out of memory and refused every GLX 1.3 window, pixmap
and pbuffer.

**Fix:** fixed in 26.12.03 (784ecc5a7). On older versions, start xfwm4
with `--vblank=off` or use a compositor's `xrender` backend.

## Harmless warnings in the log

- `Option "xkb_variant" requires a string value`: the keyboard variant
  is set to an empty string (NixOS: `services.xserver.xkb.variant = ""`).
  Leave the variant out, or ignore the warning.
- `libinput: <mouse>: Failed to set scroll to twofinger`: an InputClass
  for pointers asks for two-finger scrolling, which only touchpads have.
  Put `ScrollMethod "twofinger"` in the touchpad section only.
