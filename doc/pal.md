# Platform abstraction layer

The platform abstraction layer (PAL) exposes operating-system services through
[os/pal/pal.h](../os/pal/pal.h). Meson selects the backends at build time.
XPrism uses the layer for client identity and process information, including
the Linux sandbox hints used by Xnamespace.

## Module use

| Module | What it provides |
|---|---|
| Identity | Reads peer credentials on the accepted socket. The server stores the credentials with the client. Linux can also retain a pidfd. |
| Process | Reads command lines for logging and provides Linux cgroup hints for Xnamespace classification. |
| Platform | Reports the build's OS name and input backend. |
| Session | The PAL API opens devices and handles session changes through libseat when Meson finds it. Xorg manages its active session through `hw/xfree86/os-support/`. |
| Devices | The PAL API uses udev for device discovery and monitoring on Linux when available. The generic backend enumerates device nodes in `/dev`. Xorg discovers devices through the backends in `config/` and its DDX. |
| Restrict | The selected backend is a no-op. |

The PAL session backend and the Xorg session backend have separate
build selection. With `-Dseatd_libseat=auto`, Meson enables Xorg's
libseat path when the build has udev KMS and libseat. The PAL session
module selects libseat when the dependency is available.

## Backend details

| Area | Backend selection |
|---|---|
| Peer identity | [os/pal/identity.c](../os/pal/identity.c) selects the available credential API, including `SO_PEERCRED`, `LOCAL_PEERCRED`, `LOCAL_PEEREID`, and `getpeereid()`. The credentials available depend on the OS and kernel. |
| Process command line | FreeBSD and DragonFly BSD share a backend. OpenBSD has its own backend. Linux uses procfs. Meson selects the corresponding source in [os/pal/meson.build](../os/pal/meson.build). |
| Process classification | The Linux backend recognizes Flatpak and Snap cgroups. [Xnamespace](Xnamespace.md) uses these hints for fallback confinement of unlabeled clients. |
| Device enumeration | The [udev backend](../os/pal/linux/devices.c) reports seat membership, boot-display information, and hotplug. The [generic backend](../os/pal/generic/devices.c) enumerates DRM and input device nodes and returns `-ENOTSUP` for monitoring. |
| Xorg hotplug | Linux, FreeBSD and DragonFly BSD use [config/udev.c](../config/udev.c), on the BSDs through libudev-devd. On OpenBSD and NetBSD, [config/wscons.c](../config/wscons.c) opens the kernel's multiplexers `/dev/wskbd` and `/dev/wsmouse`, so keyboards and mice can come and go. Touchscreens and touchpads get a device of their own only if they are there when the server starts; one plugged in later acts as a mouse. |

## Development

- Use feature checks when they express the dependency. Keep platform-specific
  implementations in `os/pal/` or the legacy DDX OS directories.
- Select backends in [os/pal/meson.build](../os/pal/meson.build).
  [The OS conditional check](../test/check-os-ifdefs.sh) guards the counts
  recorded in [the baseline](../test/os-ifdefs.baseline).
- [The native unit tests](../test/pal.c) exercise peer identity, process
  information, and the session and device APIs.
