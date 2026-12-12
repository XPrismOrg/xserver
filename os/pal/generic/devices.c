/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL devices, portable backend (the BSDs, and Linux without udev): the
 * device nodes in /dev.
 *
 * GPUs are /dev/dri/cardN (DRM on FreeBSD, DragonFly, OpenBSD, NetBSD);
 * input devices are evdev nodes, /dev/input/eventN (FreeBSD, DragonFly),
 * and wscons mice and keyboards, /dev/wsmouseN and /dev/wskbdN (OpenBSD,
 * NetBSD). Every device is on seat0, and the boot display is not known.
 * Hotplug needs the platform's notification (devd, hotplug(4)), which
 * this backend doesn't have.
 */
#include <dix-config.h>

#include <dirent.h>
#include <errno.h>
#include <fnmatch.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>

#include "os/pal/pal.h"
#include "os/pal/backend.h"

static const struct {
    enum pal_device_class cls;
    const char *dir;
    const char *pattern;
} device_nodes[] = {
    { PAL_DEVICE_GPU, "/dev/dri", "card[0-9]*" },
    { PAL_DEVICE_INPUT, "/dev/input", "event[0-9]*" },
    { PAL_DEVICE_INPUT, "/dev", "wsmouse[0-9]*" },
    { PAL_DEVICE_INPUT, "/dev", "wskbd[0-9]*" },
};

int
pal_device_enumerate(enum pal_device_class cls, pal_device_proc found, void *data)
{
    if (!found || (cls != PAL_DEVICE_GPU && cls != PAL_DEVICE_INPUT))
        return -EINVAL;

    for (size_t i = 0; i < sizeof(device_nodes) / sizeof(device_nodes[0]); i++) {
        if (device_nodes[i].cls != cls)
            continue;
        DIR *dir = opendir(device_nodes[i].dir);
        if (!dir)
            continue;           /* no such devices on this platform */

        struct dirent *ent;
        while ((ent = readdir(dir))) {
            char path[sizeof(ent->d_name) + 32];
            struct stat st;

            if (fnmatch(device_nodes[i].pattern, ent->d_name, 0) != 0 ||
                snprintf(path, sizeof(path), "%s/%s", device_nodes[i].dir,
                         ent->d_name) >= (int) sizeof(path) ||
                stat(path, &st) != 0 || !S_ISCHR(st.st_mode))
                continue;
            /* wsmouse0 matches wsmouse[0-9]*, wsmouse0.ctl must not */
            if (strpbrk(ent->d_name, ".-"))
                continue;

            struct pal_device d = {
                .cls = cls,
                .devnode = path,
                .seat = "seat0",
                .devnum = st.st_rdev,
            };
            found(&d, data);
        }
        closedir(dir);
    }
    return 0;
}

int
pal_device_monitor_start(pal_device_proc added, pal_device_proc removed,
                         void *data, struct pal_device_monitor **out)
{
    (void) added;
    (void) removed;
    (void) data;
    *out = NULL;
    return -ENOTSUP;
}

void
pal_device_monitor_stop(struct pal_device_monitor *m)
{
    (void) m;
}

int
pal_backend_device_event(struct pal_device_monitor *m, const char *syspath,
                         const char *action)
{
    (void) m;
    (void) syspath;
    (void) action;
    return -ENOTSUP;
}
