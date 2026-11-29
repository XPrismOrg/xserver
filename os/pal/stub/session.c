/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL session: stub backend, for builds without libseat. Everything
 * reports "not supported".
 */
#include <dix-config.h>

#include <errno.h>
#include <stddef.h>

#include "os/pal/pal.h"
#include "os/pal/backend.h"

int
pal_session_open(const struct pal_session_callbacks *cb, void *data,
                 struct pal_session **out)
{
    (void) cb;
    (void) data;
    *out = NULL;
    return -ENOTSUP;
}

void
pal_session_close(struct pal_session *s)
{
    (void) s;
}

const char *
pal_session_seat(struct pal_session *s)
{
    (void) s;
    return "seat0";
}

int
pal_session_open_device(struct pal_session *s, const char *path, int *device_id)
{
    (void) s;
    (void) path;
    *device_id = -1;
    return -ENOTSUP;
}

void
pal_session_close_device(struct pal_session *s, int device_id)
{
    (void) s;
    (void) device_id;
}

int
pal_session_switch(struct pal_session *s, int vt)
{
    (void) s;
    (void) vt;
    return -ENOTSUP;
}

int
pal_backend_session_fd(struct pal_session *s)
{
    (void) s;
    return -ENOTSUP;
}
