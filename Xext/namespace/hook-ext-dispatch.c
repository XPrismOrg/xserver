/* SPDX-License-Identifier: X11 OR MIT OR AGPL-3.0-or-later */
/* Copyright (C) 2026 Enrico Weigelt, metux IT consult <info@metux.net> */
#define HOOK_NAME "ext-dispatch"

#include <dix-config.h>

#include <stdio.h>
#include <X11/Xdefs.h> // syncproto.h is broken
#include <X11/Xmd.h>
#include <X11/extensions/syncproto.h>
#include <X11/extensions/XIproto.h>
#include <X11/extensions/XKB.h>
#include <X11/extensions/xfixeswire.h>

#include "dix/dix_priv.h"
#include "dix/extension_priv.h"
#include "dix/registry_priv.h"
#include "Xext/xacestr.h"

#include "namespace.h"
#include "namespaceproto.h"
#include "hooks.h"

void hookExtDispatch(CallbackListPtr *pcbl, void *unused, void *calldata)
{
    XNS_HOOK_HEAD(ExtensionAccessCallbackParam);

    /* root NS has super powers */
    if (subj->ns->superPower)
        goto pass;

    /* never dispatch the namespace management extension to non-superPower
       clients (defence in depth; they cannot see it via QueryExtension) */
    if (streq(param->ext->name, XNS_EXTENSION_NAME))
        goto reject;

    switch (client->majorOp) {
        /* unrestricted access to these */
        case EXTENSION_MAJOR_BIG_REQUESTS:
        case EXTENSION_MAJOR_DAMAGE:
        case EXTENSION_MAJOR_DOUBLE_BUFFER:
        case EXTENSION_MAJOR_GENERIC_EVENT:
        case EXTENSION_MAJOR_PRESENT:
        case EXTENSION_MAJOR_XC_MISC:
        case EXTENSION_MAJOR_XRESOURCE:
            goto pass;

        /* reviewed, see hookExtAccess() */
        case EXTENSION_MAJOR_COMPOSITE:
        case EXTENSION_MAJOR_DPMS:
        case EXTENSION_MAJOR_DRI2:
        case EXTENSION_MAJOR_DRI3:
        case EXTENSION_MAJOR_GLX:
        case EXTENSION_MAJOR_RANDR:
        case EXTENSION_MAJOR_RENDER:
        case EXTENSION_MAJOR_SHM:
        case EXTENSION_MAJOR_XINERAMA:
        case EXTENSION_MAJOR_XF86_VIDMODE:
            goto pass;

        /* allow several operations */
        case EXTENSION_MAJOR_XKEYBOARD:
            if (subj->ns->allowXKeyboard)
                goto pass;
            switch (client->minorOp) {
                case X_kbUseExtension:
                case X_kbGetMap:
                case X_kbSelectEvents: // fixme: might need special filtering
                case X_kbGetState:
                case X_kbGetNames:
                case X_kbGetControls:
                case X_kbPerClientFlags:
                    goto pass;
            }
            XNS_HOOK_LOG("BLOCKED unhandled XKEYBOARD call: %s\n", param->ext->name);
            goto reject;

        /* allow if namespace has flag set */
        case EXTENSION_MAJOR_SHAPE:
            if (subj->ns->allowShape)
                goto pass;
        break;
        case EXTENSION_MAJOR_XINPUT:
            if (subj->ns->allowXInput)
                goto pass;
            switch (client->minorOp) {
                case X_ListInputDevices:
                    goto pass;
            }
        break;

        case EXTENSION_MAJOR_XFIXES:
            switch (client->minorOp) {
                case X_XFixesQueryVersion:
                case X_XFixesSetCursorName:
                case X_XFixesGetCursorName:
                case X_XFixesSelectSelectionInput:
                    goto pass;
                /* regions are the client's own; the windows, GCs and
                   pictures they come from or go to are checked by the
                   resource hook. Mesa's DRI2 and Vulkan WSI create, set
                   and destroy them. */
                case X_XFixesCreateRegion:
                case X_XFixesCreateRegionFromBitmap:
                case X_XFixesCreateRegionFromWindow:
                case X_XFixesCreateRegionFromGC:
                case X_XFixesCreateRegionFromPicture:
                case X_XFixesDestroyRegion:
                case X_XFixesSetRegion:
                case X_XFixesCopyRegion:
                case X_XFixesUnionRegion:
                case X_XFixesIntersectRegion:
                case X_XFixesSubtractRegion:
                case X_XFixesInvertRegion:
                case X_XFixesTranslateRegion:
                case X_XFixesRegionExtents:
                case X_XFixesFetchRegion:
                case X_XFixesExpandRegion:
                case X_XFixesSetGCClipRegion:
                case X_XFixesSetPictureClipRegion:
                    goto pass;
                /* the same as SHAPE */
                case X_XFixesSetWindowShapeRegion:
                    if (subj->ns->allowShape)
                        goto pass;
                    goto reject;
            }
            XNS_HOOK_LOG("BLOCKED unhandled XFIXES call: %s\n", param->ext->name);
            goto reject;
        break;

        case EXTENSION_MAJOR_SYNC:
            switch (client->minorOp) {
                case X_SyncCreateCounter:
                case X_SyncDestroyCounter:
                case X_SyncInitialize:
                case X_SyncSetCounter:
                    goto pass;
                /* fences are looked up through the resource hook; Mesa's
                   DRI3 loader triggers them and waits on the shared
                   memory fence, so refusing these hangs GL clients */
                case X_SyncCreateFence:
                case X_SyncTriggerFence:
                case X_SyncResetFence:
                case X_SyncDestroyFence:
                case X_SyncQueryFence:
                case X_SyncAwaitFence:
                    goto pass;
            }
            XNS_HOOK_LOG("REJECT unhandled SYNC call: %s\n", param->ext->name);
            goto reject;
        break;

        /* really blacklisted */
        case EXTENSION_MAJOR_MIT_SCREEN_SAVER:
        case EXTENSION_MAJOR_RECORD:
        case EXTENSION_MAJOR_SECURITY:
        case EXTENSION_MAJOR_XVIDEO:
            /* as in hookExtAccess(): allow-extension can't reopen these,
               and their opcodes are fixed, so hiding them isn't enough */
            goto reject;
        break;

        case EXTENSION_MAJOR_XTEST:
            if (XnsMayInject(subj->ns))
                goto pass;
            goto reject;
    }

    if (XnsAllowsExtension(subj->ns, param->ext->name))
        goto pass;
    XNS_HOOK_LOG("unreviewed extension call: %s\n", param->ext->name);
    goto reject;

reject:
    XNS_HOOK_LOG("rejecting extension call: %s\n", param->ext->name);
    param->status = BadAccess;
    return;

pass:
    /* leaves a denial by a hook that ran before (callbacks run newest
       first, so the capability checks run after this one) */
    return;
}
