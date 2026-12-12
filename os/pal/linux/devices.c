/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL devices, Linux backend (also SchOS): udev.
 *
 * GPUs are DRM primary nodes (/dev/dri/cardN), input devices evdev nodes
 * (/dev/input/eventN). The seat comes from udev's ID_SEAT ("seat0" when
 * unset, as logind does), the boot display flag from the PCI device's
 * boot_vga attribute. Hotplug follows udev's netlink monitor, dispatched
 * from the server's poll loop.
 */
#include <dix-config.h>

#include <errno.h>
#include <fnmatch.h>
#include <stdlib.h>
#include <string.h>
#include <libudev.h>

#include "os.h"
#include "os/pal/pal.h"
#include "os/pal/backend.h"

struct pal_device_monitor {
    struct udev *udev;
    struct udev_monitor *mon;
    int fd;
    pal_device_proc added, removed;
    void *data;
};

static const char *
class_subsystem(enum pal_device_class cls)
{
    return cls == PAL_DEVICE_GPU ? "drm" : "input";
}

static const char *
class_pattern(enum pal_device_class cls)
{
    return cls == PAL_DEVICE_GPU ? "card[0-9]*" : "event[0-9]*";
}

/* Which class @p dev belongs to; false for anything else (DRM connectors
   and render nodes, input devices without an evdev node, ...). */
static bool
device_class(struct udev_device *dev, enum pal_device_class *cls)
{
    const char *subsystem = udev_device_get_subsystem(dev);
    const char *sysname = udev_device_get_sysname(dev);

    if (!subsystem || !sysname || !udev_device_get_devnode(dev))
        return false;
    for (int c = PAL_DEVICE_GPU; c <= PAL_DEVICE_INPUT; c++) {
        if (strcmp(subsystem, class_subsystem(c)) == 0 &&
            fnmatch(class_pattern(c), sysname, 0) == 0 &&
            /* card0-DP-1 (a connector) also matches card[0-9]* */
            strchr(sysname, '-') == NULL) {
            *cls = c;
            return true;
        }
    }
    return false;
}

static const char *
device_name(struct udev_device *dev, enum pal_device_class cls)
{
    if (cls == PAL_DEVICE_INPUT) {
        struct udev_device *parent =
            udev_device_get_parent_with_subsystem_devtype(dev, "input", NULL);
        return parent ? udev_device_get_sysattr_value(parent, "name") : NULL;
    }

    struct udev_device *parent = udev_device_get_parent(dev);
    if (!parent)
        return NULL;
    const char *model = udev_device_get_property_value(parent, "ID_MODEL_FROM_DATABASE");
    return model ? model : udev_device_get_driver(parent);
}

static bool
device_boot_display(struct udev_device *dev)
{
    struct udev_device *pci =
        udev_device_get_parent_with_subsystem_devtype(dev, "pci", NULL);
    const char *boot_vga = pci ? udev_device_get_sysattr_value(pci, "boot_vga") : NULL;

    return boot_vga && strcmp(boot_vga, "1") == 0;
}

static void
device_describe(struct udev_device *dev, enum pal_device_class cls,
                struct pal_device *out)
{
    const char *seat = udev_device_get_property_value(dev, "ID_SEAT");

    *out = (struct pal_device) {
        .cls = cls,
        .devnode = udev_device_get_devnode(dev),
        .seat = seat && *seat ? seat : "seat0",
        .name = device_name(dev, cls),
        .devnum = udev_device_get_devnum(dev),
        .boot_display = cls == PAL_DEVICE_GPU && device_boot_display(dev),
    };
}

int
pal_device_enumerate(enum pal_device_class cls, pal_device_proc found, void *data)
{
    if (!found || (cls != PAL_DEVICE_GPU && cls != PAL_DEVICE_INPUT))
        return -EINVAL;

    struct udev *udev = udev_new();
    if (!udev)
        return -ENOMEM;
    struct udev_enumerate *en = udev_enumerate_new(udev);
    if (!en) {
        udev_unref(udev);
        return -ENOMEM;
    }
    int ret = udev_enumerate_add_match_subsystem(en, class_subsystem(cls));
    if (ret >= 0)
        ret = udev_enumerate_add_match_sysname(en, class_pattern(cls));
    if (ret >= 0)
        ret = udev_enumerate_scan_devices(en);

    struct udev_list_entry *entry;
    udev_list_entry_foreach(entry, ret < 0 ? NULL : udev_enumerate_get_list_entry(en)) {
        struct udev_device *dev =
            udev_device_new_from_syspath(udev, udev_list_entry_get_name(entry));
        enum pal_device_class c;

        if (dev && device_class(dev, &c) && c == cls) {
            struct pal_device d;

            device_describe(dev, c, &d);
            found(&d, data);
        }
        if (dev)
            udev_device_unref(dev);
    }

    udev_enumerate_unref(en);
    udev_unref(udev);
    return ret < 0 ? ret : 0;
}

/* One udev event: report additions and removals of devices we know.
   Other actions (change, bind, ...) are of no interest here.
   1 if a callback ran, 0 if not. */
static int
monitor_event(struct pal_device_monitor *m, struct udev_device *dev,
              const char *action)
{
    enum pal_device_class cls;
    struct pal_device d;
    pal_device_proc proc;

    if (!action)
        return 0;
    if (strcmp(action, "add") == 0)
        proc = m->added;
    else if (strcmp(action, "remove") == 0)
        proc = m->removed;
    else
        return 0;
    if (!proc || !device_class(dev, &cls))
        return 0;
    device_describe(dev, cls, &d);
    proc(&d, m->data);
    return 1;
}

static void
monitor_readable(int fd, int ready, void *data)
{
    struct pal_device_monitor *m = data;
    struct udev_device *dev;

    (void) fd;
    (void) ready;
    while ((dev = udev_monitor_receive_device(m->mon))) {
        monitor_event(m, dev, udev_device_get_action(dev));
        udev_device_unref(dev);
    }
}

int
pal_device_monitor_start(pal_device_proc added, pal_device_proc removed,
                         void *data, struct pal_device_monitor **out)
{
    struct pal_device_monitor *m = calloc(1, sizeof(*m));

    *out = NULL;
    if (!m)
        return -ENOMEM;
    m->added = added;
    m->removed = removed;
    m->data = data;
    m->fd = -1;

    int ret = -ENOMEM;
    m->udev = udev_new();
    if (m->udev)
        m->mon = udev_monitor_new_from_netlink(m->udev, "udev");
    if (!m->mon)
        goto fail;
    if ((ret = udev_monitor_filter_add_match_subsystem_devtype(m->mon, "drm", NULL)) < 0 ||
        (ret = udev_monitor_filter_add_match_subsystem_devtype(m->mon, "input", NULL)) < 0 ||
        (ret = udev_monitor_enable_receiving(m->mon)) < 0)
        goto fail;
    m->fd = udev_monitor_get_fd(m->mon);
    if (m->fd < 0 || !SetNotifyFd(m->fd, monitor_readable, X_NOTIFY_READ, m)) {
        m->fd = -1;
        ret = -EIO;
        goto fail;
    }
    *out = m;
    return 0;

fail:
    pal_device_monitor_stop(m);
    return ret < 0 ? ret : -EIO;
}

void
pal_device_monitor_stop(struct pal_device_monitor *m)
{
    if (!m)
        return;
    if (m->fd >= 0)
        RemoveNotifyFd(m->fd);
    if (m->mon)
        udev_monitor_unref(m->mon);
    if (m->udev)
        udev_unref(m->udev);
    free(m);
}

int
pal_backend_device_event(struct pal_device_monitor *m, const char *syspath,
                         const char *action)
{
    /* libudev has no setter for a device's action: pass it alongside */
    struct udev_device *dev = udev_device_new_from_syspath(m->udev, syspath);

    if (!dev)
        return -ENOENT;
    int ret = monitor_event(m, dev, action);
    udev_device_unref(dev);
    return ret;
}
