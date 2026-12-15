/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL session, libseat backend (seatd or logind; Linux, FreeBSD,
 * DragonFly, NetBSD). libseat picks the session manager itself, and
 * LIBSEAT_BACKEND overrides it ("noop" opens devices directly, for root
 * or tests).
 *
 * Seat events arrive on libseat's fd, which the server's poll loop
 * watches; callbacks run from the main loop. The session is not active
 * right away with every session manager: activate() says when it is.
 *
 * The Xorg DDX still has its own libseat code
 * (hw/xfree86/os-support/shared/seatd-libseat.c); a process must take
 * the seat only once, so it cannot use both.
 */
#include <dix-config.h>

#include <errno.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <libseat.h>

#include "os.h"
#include "os/pal/pal.h"
#include "os/pal/backend.h"

struct pal_session {
    struct libseat *seat;
    int fd;
    struct pal_session_callbacks cb;
    void *data;
    bool active;
};

static void
seat_enable(struct libseat *seat, void *data)
{
    struct pal_session *s = data;

    (void) seat;
    s->active = true;
    if (s->cb.activate)
        s->cb.activate(s->data);
}

static void
seat_disable(struct libseat *seat, void *data)
{
    struct pal_session *s = data;

    s->active = false;
    if (s->cb.deactivate)
        s->cb.deactivate(s->data);
    /* devices are no longer used: let the switch go ahead */
    libseat_disable_seat(seat);
}

static const struct libseat_seat_listener seat_listener = {
    .enable_seat = seat_enable,
    .disable_seat = seat_disable,
};

/* has the other end of libseat's connection closed it? libseat's seatd
   backend takes that for "no events" and reports no error. */
static bool
connection_closed(int fd)
{
    char c;

    return recv(fd, &c, 1, MSG_PEEK | MSG_DONTWAIT) == 0;
}

static void
seat_readable(int fd, int ready, void *data)
{
    struct pal_session *s = data;

    (void) ready;
    if (libseat_dispatch(s->seat, 0) >= 0 && !connection_closed(fd))
        return;
    /* the session manager went away. Its fd stays readable: stop watching
       it, or the main loop spins */
    LogMessageVerb(X_WARNING, 1, "session: lost the session manager\n");
    RemoveNotifyFd(s->fd);
    s->fd = -1;
    if (s->active) {
        s->active = false;
        if (s->cb.deactivate)
            s->cb.deactivate(s->data);
    }
}

int
pal_session_open(const struct pal_session_callbacks *cb, void *data,
                 struct pal_session **out)
{
    struct pal_session *s = calloc(1, sizeof(*s));

    *out = NULL;
    if (!s)
        return -ENOMEM;
    if (cb)
        s->cb = *cb;
    s->data = data;
    s->fd = -1;

    s->seat = libseat_open_seat(&seat_listener, s);
    if (!s->seat) {
        int err = errno ? errno : ENOTSUP;
        free(s);
        return -err;
    }
    s->fd = libseat_get_fd(s->seat);
    if (s->fd < 0 || !SetNotifyFd(s->fd, seat_readable, X_NOTIFY_READ, s)) {
        s->fd = -1;
        pal_session_close(s);
        return -EIO;
    }
    /* events already queued, such as the session being active now */
    if (libseat_dispatch(s->seat, 0) < 0) {
        int err = errno ? errno : EIO;
        pal_session_close(s);
        return -err;
    }
    *out = s;
    return 0;
}

void
pal_session_close(struct pal_session *s)
{
    if (!s)
        return;
    if (s->fd >= 0)
        RemoveNotifyFd(s->fd);
    if (s->seat)
        libseat_close_seat(s->seat);
    free(s);
}

const char *
pal_session_seat(struct pal_session *s)
{
    const char *name = s ? libseat_seat_name(s->seat) : NULL;

    return name ? name : "seat0";
}

int
pal_session_open_device(struct pal_session *s, const char *path, int *device_id)
{
    int fd = -1;

    *device_id = -1;
    if (!s)
        return -EINVAL;
    if (!s->active)
        return -EACCES;
    int id = libseat_open_device(s->seat, path, &fd);
    if (id < 0)
        return errno ? -errno : -EIO;
    *device_id = id;
    return fd;
}

void
pal_session_close_device(struct pal_session *s, int device_id)
{
    if (s && device_id >= 0)
        libseat_close_device(s->seat, device_id);
}

int
pal_session_switch(struct pal_session *s, int vt)
{
    if (!s)
        return -EINVAL;
    if (vt < 1)
        return -EINVAL;
    return libseat_switch_session(s->seat, vt) < 0 ? (errno ? -errno : -EIO) : 0;
}

int
pal_backend_session_fd(struct pal_session *s)
{
    return s ? s->fd : -EINVAL;
}
