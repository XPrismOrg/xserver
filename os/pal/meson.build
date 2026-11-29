# XPrism Platform Abstraction Layer, see os/pal/pal.h and doc/pal.md.
# Backends are picked here, at build time.

pal_system = host_machine.system()

pal_platform_names = {
    'linux': 'linux',
    'freebsd': 'freebsd',
    'openbsd': 'openbsd',
    'netbsd': 'netbsd',
    'dragonfly': 'dragonfly',
    'sunos': 'sunos',
    'gnu': 'gnu',
}
pal_input_backends = {
    'linux': 'libinput',
    'freebsd': 'libinput',
    'dragonfly': 'libinput',
    'openbsd': 'wscons',
    'netbsd': 'wscons',
}

srcs_pal = [
    'pal/identity.c',
    'pal/platform.c',
    'pal/process.c',
    'pal/stub/restrict.c',
]
pal_deps = []

# session: libseat (seatd or logind) where available
if seat_libseat_dep.found()
    srcs_pal += 'pal/libseat/session.c'
    pal_deps += seat_libseat_dep
else
    srcs_pal += 'pal/stub/session.c'
endif

# devices: udev on Linux, the nodes in /dev elsewhere
if pal_system == 'linux' and udev_dep.found()
    srcs_pal += 'pal/linux/devices.c'
    pal_deps += udev_dep
else
    srcs_pal += 'pal/generic/devices.c'
endif

# sandbox hints and pidfds
if pal_system == 'linux'
    srcs_pal += 'pal/linux/process.c'
else
    srcs_pal += 'pal/generic/process.c'
endif

# process command lines
srcs_pal += 'pal/procfs/cmdline.c'
if pal_system in ['freebsd', 'dragonfly']
    srcs_pal += 'pal/freebsd/cmdline.c'
elif pal_system == 'openbsd'
    srcs_pal += 'pal/openbsd/cmdline.c'
elif pal_system == 'sunos'
    srcs_pal += 'pal/sunos/cmdline.c'
else
    srcs_pal += 'pal/procfs/default.c'
endif

pal_c_args = [
    '-DPAL_PLATFORM_NAME="@0@"'.format(pal_platform_names.get(pal_system, 'unknown')),
    '-DPAL_INPUT_BACKEND="@0@"'.format(pal_input_backends.get(pal_system, 'none')),
]
