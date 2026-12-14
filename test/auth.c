/* SPDX-License-Identifier: MIT
 *
 * Tests for the authorization layer (os/auth.c).
 */

/* Test relies on assert() */
#undef NDEBUG

#include <dix-config.h>

#include <assert.h>
#include <string.h>

#include "os/auth.h"
#include "tests-common.h"

#define MIT XAUTH_PROTO_MIT

static XID
add(const char *proto, char *data, unsigned len)
{
    return AddAuthorization(strlen(proto), proto, len, data);
}

static XID
find(const char *proto, const char *data, unsigned len)
{
    return FindAuthorization(strlen(proto), proto, len, data);
}

static int
del(const char *proto, const char *data, unsigned len)
{
    return RemoveAuthorization(strlen(proto), proto, len, data);
}

/* FindAuthorization() tells a known cookie from a new one, which
   AddAuthorization() can't: it returns the known entry's ID */
static void
auth_find_mit(void)
{
    char a[16] = "auth-test-mit-a", b[16] = "auth-test-mit-b";

    assert(find(MIT, a, sizeof(a)) == 0);
    XID id = add(MIT, a, sizeof(a));
    assert(id != 0);
    assert(find(MIT, a, sizeof(a)) == id);
    assert(add(MIT, a, sizeof(a)) == id);
    assert(find(MIT, b, sizeof(b)) == 0);
    assert(find(MIT, a, sizeof(a) - 1) == 0);
    assert(find("NO-SUCH-PROTOCOL", a, sizeof(a)) == 0);

    assert(del(MIT, a, sizeof(a)) == 1);
    assert(find(MIT, a, sizeof(a)) == 0);
}

#ifdef HASXDMAUTH
/* removing one XDM-AUTHORIZATION-1 entry leaves the others registered */
static void
auth_remove_xdm_keeps_others(void)
{
    char d[3][16];

    for (int i = 0; i < 3; i++) {
        memset(d[i], 'a' + i, sizeof(d[i]));
        d[i][8] = '\0';     /* the key's first octet must be zero */
    }

    XID id[3];
    for (int i = 0; i < 3; i++) {
        id[i] = add(XAUTH_PROTO_XDM, d[i], 16);
        assert(id[i] != 0);
    }
    for (int i = 0; i < 3; i++)
        assert(find(XAUTH_PROTO_XDM, d[i], 16) == id[i]);

    /* d[1] is in the middle of the list: d[2] was added last, so it's
       in front of it */
    assert(del(XAUTH_PROTO_XDM, d[1], 16) == 1);
    assert(find(XAUTH_PROTO_XDM, d[1], 16) == 0);
    assert(find(XAUTH_PROTO_XDM, d[0], 16) == id[0]);
    assert(find(XAUTH_PROTO_XDM, d[2], 16) == id[2]);

    assert(del(XAUTH_PROTO_XDM, d[0], 16) == 1);
    assert(del(XAUTH_PROTO_XDM, d[2], 16) == 1);
    assert(del(XAUTH_PROTO_XDM, d[2], 16) == 0);
}
#endif

const testfunc_t*
auth_test(void)
{
    static const testfunc_t testfuncs[] = {
        auth_find_mit,
#ifdef HASXDMAUTH
        auth_remove_xdm_keeps_others,
#endif
        NULL,
    };

    return testfuncs;
}
