/**
 * Copyright © 2009 Red Hat, Inc.
 *
 *  Permission is hereby granted, free of charge, to any person obtaining a
 *  copy of this software and associated documentation files (the "Software"),
 *  to deal in the Software without restriction, including without limitation
 *  the rights to use, copy, modify, merge, publish, distribute, sublicense,
 *  and/or sell copies of the Software, and to permit persons to whom the
 *  Software is furnished to do so, subject to the following conditions:
 *
 *  The above copyright notice and this permission notice (including the next
 *  paragraph) shall be included in all copies or substantial portions of the
 *  Software.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 *  IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 *  FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
 *  THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 *  LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
 *  FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
 *  DEALINGS IN THE SOFTWARE.
 */

/* Test relies on assert() */
#undef NDEBUG

#include <dix-config.h>

#include <xkb-config.h>

#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ctype.h>
#include <unistd.h>
#include <math.h>
#include <X11/X.h>
#include <X11/Xproto.h>
#include <X11/keysym.h>
#include <X11/Xatom.h>
#include <X11/extensions/XKMformat.h>

#include "include/misc.h"
#include "Xext/xkeyboard/xkbsrv_priv.h"
#include "Xext/xkeyboard/xkbgeom_priv.h"
#include "Xext/xkeyboard/xkbtext_priv.h"

#include "inputstr.h"
#include "opaque.h"
#include "property.h"

#include "tests-common.h"

/**
 * Initialize an empty XkbRMLVOSet.
 * Call XkbGetRulesDflts to obtain the default ruleset.
 * Compare obtained ruleset with the built-in defaults.
 *
 * Result: RMLVO defaults are the same as obtained.
 */
static void
xkb_get_rules_test(void)
{
    XkbRMLVOSet rmlvo = { NULL };
    XkbGetRulesDflts(&rmlvo);

    assert(rmlvo.rules);
    assert(rmlvo.model);
    assert(rmlvo.layout);
    assert(rmlvo.variant);
    assert(rmlvo.options);
    assert(strcmp(rmlvo.rules, XKB_DFLT_RULES) == 0);
    assert(strcmp(rmlvo.model, XKB_DFLT_MODEL) == 0);
    assert(strcmp(rmlvo.layout, XKB_DFLT_LAYOUT) == 0);
    assert(strcmp(rmlvo.variant, XKB_DFLT_VARIANT) == 0);
    assert(strcmp(rmlvo.options, XKB_DFLT_OPTIONS) == 0);

    XkbFreeRMLVOSet(&rmlvo, FALSE);
}

/**
 * Initialize an random XkbRMLVOSet.
 * Call XkbGetRulesDflts to obtain the default ruleset.
 * Compare obtained ruleset with the built-in defaults.
 * Result: RMLVO defaults are the same as obtained.
 */
static void
xkb_set_rules_test(void)
{
    XkbRMLVOSet rmlvo;
    XkbRMLVOSet rmlvo_new = { NULL };

    XkbInitRules(&rmlvo, "test-rules", "test-model", "test-layout",
                         "test-variant", "test-options");
    assert(rmlvo.rules);
    assert(rmlvo.model);
    assert(rmlvo.layout);
    assert(rmlvo.variant);
    assert(rmlvo.options);

    XkbSetRulesDflts(&rmlvo);
    XkbGetRulesDflts(&rmlvo_new);

    /* XkbGetRulesDflts strdups the values */
    assert(rmlvo.rules != rmlvo_new.rules);
    assert(rmlvo.model != rmlvo_new.model);
    assert(rmlvo.layout != rmlvo_new.layout);
    assert(rmlvo.variant != rmlvo_new.variant);
    assert(rmlvo.options != rmlvo_new.options);

    assert(strcmp(rmlvo.rules, rmlvo_new.rules) == 0);
    assert(strcmp(rmlvo.model, rmlvo_new.model) == 0);
    assert(strcmp(rmlvo.layout, rmlvo_new.layout) == 0);
    assert(strcmp(rmlvo.variant, rmlvo_new.variant) == 0);
    assert(strcmp(rmlvo.options, rmlvo_new.options) == 0);

    XkbFreeRMLVOSet(&rmlvo, FALSE);
    XkbFreeRMLVOSet(&rmlvo_new, FALSE);
}

/**
 * Get the default RMLVO set.
 * Set the default RMLVO set.
 * Get the default RMLVO set.
 * Repeat the last two steps.
 *
 * Result: RMLVO set obtained is the same as previously set.
 */
static void
xkb_set_get_rules_test(void)
{
/* This test failed before XkbGetRulesDftlts changed to strdup.
   We test this twice because the first time using XkbGetRulesDflts we obtain
   the built-in defaults. The unexpected free isn't triggered until the second
   XkbSetRulesDefaults.
 */
    XkbRMLVOSet rmlvo = { NULL };
    XkbRMLVOSet rmlvo_backup;

    XkbGetRulesDflts(&rmlvo);

    /* pass 1 */
    XkbSetRulesDflts(&rmlvo);
    XkbFreeRMLVOSet(&rmlvo, FALSE);
    XkbGetRulesDflts(&rmlvo);

    /* Make a backup copy */
    rmlvo_backup.rules = strdup(rmlvo.rules);
    rmlvo_backup.layout = strdup(rmlvo.layout);
    rmlvo_backup.model = strdup(rmlvo.model);
    rmlvo_backup.variant = strdup(rmlvo.variant);
    rmlvo_backup.options = strdup(rmlvo.options);

    /* pass 2 */
    XkbSetRulesDflts(&rmlvo);

    /* This test is iffy, because strictly we may be comparing against already
     * freed memory */
    assert(rmlvo.rules);
    assert(rmlvo.model);
    assert(rmlvo.layout);
    assert(rmlvo.variant);
    assert(rmlvo.options);
    assert(rmlvo_backup.rules);
    assert(rmlvo_backup.model);
    assert(rmlvo_backup.layout);
    assert(rmlvo_backup.variant);
    assert(rmlvo_backup.options);

    assert(strcmp(rmlvo.rules, rmlvo_backup.rules) == 0);
    assert(strcmp(rmlvo.model, rmlvo_backup.model) == 0);
    assert(strcmp(rmlvo.layout, rmlvo_backup.layout) == 0);
    assert(strcmp(rmlvo.variant, rmlvo_backup.variant) == 0);
    assert(strcmp(rmlvo.options, rmlvo_backup.options) == 0);

    XkbFreeRMLVOSet(&rmlvo, FALSE);
    XkbGetRulesDflts(&rmlvo);
    assert(strcmp(rmlvo.rules, rmlvo_backup.rules) == 0);
    assert(strcmp(rmlvo.model, rmlvo_backup.model) == 0);
    assert(strcmp(rmlvo.layout, rmlvo_backup.layout) == 0);
    assert(strcmp(rmlvo.variant, rmlvo_backup.variant) == 0);
    assert(strcmp(rmlvo.options, rmlvo_backup.options) == 0);

    XkbFreeRMLVOSet(&rmlvo, FALSE);
    XkbFreeRMLVOSet(&rmlvo_backup, FALSE);
}

/* the text forms the server writes for xkbcomp, longest cases included */
static void
xkb_text_test(void)
{
    assert(strcmp(XkbModMaskText(0x7f, XkbCFile),
                  "ShiftMask|LockMask|ControlMask|Mod1Mask|Mod2Mask|Mod3Mask|Mod4Mask") == 0);
    assert(strcmp(XkbModMaskText(0x05, XkbXKBFile), "Shift+Control") == 0);
    assert(strcmp(XkbModMaskText(0xff, XkbXKBFile), "all") == 0);
    assert(strcmp(XkbModMaskText(0, XkbCFile), "0") == 0);

    assert(strcmp(XkbControlsMaskText(XkbRepeatKeysMask | XkbSlowKeysMask, XkbCFile),
                  "XkbRepeatKeysMask|XkbSlowKeysMask") == 0);
    assert(strcmp(XkbControlsMaskText(XkbRepeatKeysMask | XkbSlowKeysMask, XkbXKBFile),
                  "repeatKeys+slowKeys") == 0);

    char raw[] = { 'a', '\n', '\001', '\377', 'b', '\0' };
    assert(strcmp(XkbStringText(raw, XkbXKBFile), "a\\n\\01\\0377b") == 0);
}

/* a keymap whose last key code is low, over one that uses all of them */
static void
xkb_copy_keymap_test(void)
{
    XkbDescPtr big = XkbAllocKeyboard(), small = XkbAllocKeyboard();

    assert(big && small);
    big->min_key_code = small->min_key_code = 8;
    big->max_key_code = 255;
    small->max_key_code = 40;
    XkbDescPtr both[] = { big, small };
    for (int i = 0; i < 2; i++) {
        int keys = both[i]->max_key_code + 1;

        assert(XkbAllocClientMap(both[i], XkbAllClientInfoMask, 0) == Success);
        assert(XkbAllocServerMap(both[i], XkbAllServerInfoMask, 0) == Success);
        assert(XkbAllocNames(both[i], XkbKeyNamesMask, 0, 0) == Success);
        memset(both[i]->map->modmap, i + 1, keys);
        memset(both[i]->server->explicit, i + 1, keys);
        memset(both[i]->server->vmodmap, i + 1, keys * sizeof(unsigned short));
        memset(both[i]->names->keys, 'a' + i, keys * sizeof(XkbKeyNameRec));
    }

    assert(XkbCopyKeymap(big, small));
    for (int key = 0; key < 256; key++) {
        bool used = key <= 40;

        assert(big->map->modmap[key] == (used ? 2 : 0));
        assert(big->server->explicit[key] == (used ? 2 : 0));
        assert(big->server->vmodmap[key] == (used ? 0x0202 : 0));
        assert(big->names->keys[key].name[3] == (used ? 'b' : 0));
    }
    XkbFreeKeyboard(big, XkbAllComponentsMask, TRUE);

    /* and into a new one */
    big = XkbAllocKeyboard();
    assert(big && XkbCopyKeymap(big, small));
    assert(big->server->explicit[40] == 2 && big->server->explicit[41] == 0);
    XkbFreeKeyboard(big, XkbAllComponentsMask, TRUE);
    XkbFreeKeyboard(small, XkbAllComponentsMask, TRUE);
}

const testfunc_t*
xkb_test(void)
{
    static const testfunc_t testfuncs[] = {
        xkb_text_test,
        xkb_set_get_rules_test,
        xkb_get_rules_test,
        xkb_set_rules_test,
        xkb_copy_keymap_test,
        NULL,
    };
    return testfuncs;
}
