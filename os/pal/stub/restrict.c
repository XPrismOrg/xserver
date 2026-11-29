/* SPDX-License-Identifier: MIT OR X11
 *
 * PAL restrict: no-op backend, until the real ones (Landlock, pledge and
 * unveil, Capsicum) land.
 */
#include <dix-config.h>

#include "os/pal/pal.h"

int
pal_restrict_self(enum pal_restrict_stage stage)
{
    (void) stage;
    return 0;
}
