/* SPDX-License-Identifier: X11 OR MIT OR AGPL-3.0-or-later */
/* Copyright (C) 2026 Enrico Weigelt, metux IT consult <info@metux.net> */
#define HOOK_NAME "resource"

#include <dix-config.h>

#include <inttypes.h>
#include <X11/extensions/XI2proto.h>

#include "dix/dix_priv.h"
#include "dix/extension_priv.h"
#include "dix/registry_priv.h"
#include "dix/window_priv.h"
#include "Xext/xacestr.h"

#include "namespace.h"
#include "hooks.h"

static int checkAllowed(Mask requested, Mask allowed) {
    return ((requested & allowed) == requested);
}

static bool XnsIsVirtualRoot(WindowPtr pWin)
{
    struct Xnamespace *walk;

    xorg_list_for_each_entry(walk, &ns_list, entry)
        if (walk->rootWindow == pWin && pWin->parent)
            return true;
    return false;
}

void hookResourceAccess(CallbackListPtr *pcbl, void *unused, void *calldata)
{
    XNS_HOOK_HEAD(XaceResourceAccessRec);
    ClientPtr owner = dixLookupXIDOwner(param->id);
    struct XnamespaceClientPriv *obj = XnsClientPriv(owner);

    // server can do anything
    if (param->client == serverClient)
        goto pass;

    // The virtual roots are ours: nobody may destroy them, or move them into
    // a window that is destroyed later. ns->rootWindow would be left dangling.
    if (param->rtype == X11_RESTYPE_WINDOW &&
        ((param->access_mode & DixDestroyAccess) ||
         (client->majorOp == X_ReparentWindow && (param->access_mode & DixManageAccess))) &&
        XnsIsVirtualRoot((WindowPtr) param->res))
        goto reject;

    // no restriction on super power
    if (subj->ns->superPower)
        goto pass;

    // special filtering for windows: block transparency for untrusted clients
    if (param->rtype == X11_RESTYPE_WINDOW) {
        WindowPtr pWindow = (WindowPtr) param->res;
        if (param->access_mode & DixCreateAccess) {
            if (!subj->ns->allowTransparency) {
                pWindow->forcedBG = TRUE;
            }
        }
    }

    // resource access inside same namespace is always permitted
    if (XnsClientSameNS(subj, obj))
        goto pass;

    // answering a SelectionRequest from another namespace (hook-selection.c)
    if (param->rtype == X11_RESTYPE_WINDOW && client->requestBuffer) {
        if (client->majorOp == X_ChangeProperty &&
            checkAllowed(param->access_mode, DixSetPropAccess)) {
            const xChangePropertyReq *req = client->requestBuffer;
            /* a zero-length write ends an INCR transfer */
            if (req->window == param->id &&
                XnsSelReplyMayChangeProperty(client, param->id, req->property,
                                             req->nUnits == 0))
                goto pass;
        }
        /* INCR: the owner watches the requestor delete the property */
        if (client->majorOp == X_ChangeWindowAttributes &&
            param->access_mode == DixReceiveAccess) {
            const xChangeWindowAttributesReq *req = client->requestBuffer;
            if (req->window == param->id && req->valueMask == CWEventMask &&
                client->req_len == bytes_to_int32(sizeof(*req)) + 1 &&
                (((const CARD32 *) &req[1])[0] & ~PropertyChangeMask) == 0 &&
                XnsSelReplyMayWatch(client, param->id))
                goto pass;
        }
        if (client->majorOp == X_SendEvent &&
            checkAllowed(param->access_mode, DixSendAccess) &&
            XnsSelReplyPending(client, param->id))
            goto pass;  /* the send hook checks the event itself */
    }

    // check for root windows (screen or ns-virtual)
    if (param->rtype == X11_RESTYPE_WINDOW) {
        WindowPtr pWindow = (WindowPtr) param->res;

        /* white-listed operations on namespace's virtual root window */
        if (pWindow == subj->ns->rootWindow) {
            switch (client->majorOp) {
                case X_DeleteProperty:
                case X_ChangeProperty:
                case X_GetProperty:
                case X_RotateProperties:
                case X_QueryTree:
                    goto pass;
            }
            XNS_HOOK_LOG("unhandled access to NS' virtual root window 0x%0lx\n", (unsigned long)pWindow->drawable.id);
        }

        /* white-listed operations on actual root window */
        if (pWindow && (pWindow == pWindow->drawable.pScreen->root)) {
            switch (client->majorOp) {
                case X_CreateWindow:
                    if (checkAllowed(param->access_mode, DixAddAccess))
                        goto pass;
                break;

                case X_CreateGC:
                case X_CreatePixmap:
                case X_CreateColormap:
                    if (checkAllowed(param->access_mode, DixGetAttrAccess))
                        goto pass;
                break;

                // we reach here when destroying a top-level window:
                // ProcDestroyWindow() checks whether one may remove a child
                // from it's parent.
                case X_DestroyWindow:
                    if (param->access_mode == DixRemoveAccess)
                        goto pass;
                break;

                case X_TranslateCoords:
                case X_QueryTree:
                    goto pass;

                case X_ChangeWindowAttributes:
                case X_QueryPointer:
                    goto reject;

                case X_SendEvent:
                    /* send hook needs to take care of this */
                    goto pass;

                case EXTENSION_MAJOR_XINPUT:
                    switch(client->minorOp) {
                        // needed by xeyes. we should filter the mask
                        case X_XISelectEvents:
                            goto pass;
                    }
                    XNS_HOOK_LOG("unhandled XI operation on (real) root window\n");
                    goto reject;
            }
        }
    }

    /* server resources */
    if (obj->isServer) {
        if (param->rtype == X11_RESTYPE_COLORMAP) {
            if (checkAllowed(param->access_mode, DixReadAccess | DixGetPropAccess | DixUseAccess | DixGetAttrAccess | DixAddAccess))
                goto pass;
        }

        if (param->rtype == X11_RESTYPE_WINDOW) {
            /* allowed ones should already been catched above */
            XNS_HOOK_LOG("REJECT server owned window 0x%0lx!\n", (unsigned long)((WindowPtr)param->res)->drawable.id);
            goto reject;
        }

        if (checkAllowed(param->access_mode, DixReadAccess))
            goto pass;
    }

reject: ;
    char accModeStr[128];
    LookupDixAccessName(param->access_mode, (char*)&accModeStr, sizeof(accModeStr));

    XNS_HOOK_LOG("BLOCKED access 0x%07lx %s to %s 0x%06lx of client %d @ %s\n",
        (unsigned long)param->access_mode,
        accModeStr,
        LookupResourceName(param->rtype),
        (unsigned long)param->id,
        owner->index, // resource owner
        obj->ns->name);

    param->status = BadAccess;
    return;

pass:
    /* leaves a denial by a hook that ran before: callbacks run newest
       first, so a security module initialized after Xnamespace (SELinux)
       has already decided */
    return;
}
