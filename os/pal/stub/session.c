/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL session/restrict: stub backend, until the real backends
 * (libseat, logind, pledge, Landlock) land. The session reports "not
 * supported"; restrict does nothing.
 */
#include <dix-config.h>

#include <errno.h>
#include <stddef.h>

#include "os/pal/pal.h"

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
pal_restrict_self(enum pal_restrict_stage stage)
{
    (void) stage;
    return 0;
}
