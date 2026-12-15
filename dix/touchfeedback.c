/* SPDX-License-Identifier: MIT */

#include <dix-config.h>
#include <math.h>
#include <X11/extensions/render.h>

#include "dix/colormap_priv.h"
#include "dix/dix_priv.h"
#include "dix/selection_priv.h"
#include "dix/touchfeedback.h"
#include "dix/window_priv.h"
#include "eventstr.h"
#include "inputstr.h"
#include "picturestr.h"
#include "resource.h"

#define EFFECT_SIZE 192
#define TRAIL_LENGTH 9
#define TRAIL_MS 150
#define FADE_MS 220
#define FRAME_MS 16
#define MAX_EFFECTS 32

Bool touchFeedbackEnabled = TRUE;
Bool touchHoldEnabled = TRUE;

typedef struct {
    int x, y;
    CARD32 time;
} Sample;

typedef struct {
    uint32_t id;
    int source;
    ScreenPtr screen;
    XID window;
    PicturePtr picture;
    XID colormap;
    int x, y, start_x, start_y;
    int window_x, window_y;
    CARD32 start, end, hold_stopped;
    Bool down, hold;
    Sample trail[TRAIL_LENGTH];
    int next_sample;
    int samples;
} TouchEffect;

static TouchEffect effects[MAX_EFFECTS];
static OsTimerPtr timer;

static Bool
CompositorRunning(ScreenPtr screen)
{
    char name[32];
    Selection *selection;
    snprintf(name, sizeof(name), "_NET_WM_CM_S%d", screen->myNum);
    Atom atom = MakeAtom(name, strlen(name), FALSE);
    return atom != None &&
        dixLookupSelection(&selection, atom, serverClient, DixGetAttrAccess) == Success &&
        selection->window != None;
}

static WindowPtr
EffectWindow(const TouchEffect *effect)
{
    WindowPtr window;
    return effect->window &&
        dixLookupWindow(&window, effect->window, serverClient, DixReadAccess) == Success
        ? window : NULL;
}

static void
DestroyEffect(TouchEffect *effect)
{
    if (EffectWindow(effect)) {
        if (effect->picture)
            FreePicture(effect->picture, 0);
        FreeResource(effect->window, X11_RESTYPE_NONE);
    }
    if (effect->colormap)
        FreeResource(effect->colormap, X11_RESTYPE_NONE);
    *effect = (TouchEffect) { 0 };
}

static VisualPtr
FindAlphaVisual(ScreenPtr screen, PictFormatPtr *format)
{
    for (int i = 0; i < screen->numDepths; i++) {
        DepthPtr depth = &screen->allowedDepths[i];
        if (depth->depth != 32)
            continue;
        for (int j = 0; j < depth->numVids; j++) {
            for (int k = 0; k < screen->numVisuals; k++) {
                VisualPtr visual = &screen->visuals[k];
                if (visual->vid != depth->vids[j])
                    continue;
                *format = PictureMatchVisual(screen, depth->depth, visual);
                if (*format && (*format)->direct.alphaMask)
                    return visual;
                break;
            }
        }
    }
    return NULL;
}

static Bool
CreateEffectWindow(TouchEffect *effect)
{
    ScreenPtr screen = effect->screen;
    PictFormatPtr format = NULL;
    ColormapPtr cmap;
    int error;

    if (!GetPictureScreenIfSet(screen) || !CompositorRunning(screen)) {
        LogMessageVerb(X_INFO, 5, "touch feedback: no compositor on screen %d\n", screen->myNum);
        return FALSE;
    }
    VisualPtr visual = FindAlphaVisual(screen, &format);
    if (!visual) {
        LogMessageVerb(X_INFO, 5, "touch feedback: no alpha visual on screen %d\n", screen->myNum);
        return FALSE;
    }

    XID cid = dixAllocServerXID();
    if (dixCreateColormap(cid, screen, visual, &cmap, AllocNone, serverClient) != Success)
        return FALSE;
    effect->colormap = cid;

    XID attributes[] = { 0, 0, TRUE, cid };
    WindowPtr window = dixCreateWindow(dixAllocServerXID(), screen->root,
                                       effect->x - EFFECT_SIZE / 2,
                                       effect->y - EFFECT_SIZE / 2,
                                       EFFECT_SIZE, EFFECT_SIZE, 0, InputOutput,
                                       CWBackPixel | CWBorderPixel | CWOverrideRedirect | CWColormap,
                                       attributes, 32, serverClient, visual->vid, &error);
    if (!window || !AddResource(window->drawable.id, X11_RESTYPE_WINDOW, window)) {
        LogMessageVerb(X_INFO, 5, "touch feedback: cannot create window (%d)\n", error);
        return FALSE;
    }
    effect->window = window->drawable.id;
    effect->window_x = effect->x;
    effect->window_y = effect->y;
    if (!MakeWindowOptional(window))
        return FALSE;
    window->optional->inputShape = RegionCreate(NULL, 0);
    if (!window->optional->inputShape)
        return FALSE;
    effect->picture = CreatePicture(0, &window->drawable, format, 0, NULL,
                                    serverClient, &error);
    if (!effect->picture)
        return FALSE;
    MapWindow(window, serverClient);
    return TRUE;
}

static double
SmoothStep(double t)
{
    t = min(1.0, max(0.0, t));
    return t * t * (3.0 - 2.0 * t);
}

static void
DrawDisk(PicturePtr picture, int x, int y, int radius, int thickness,
         double opacity, Bool light)
{
    xRectangle rows[4 * 33];
    int count = 0;
    CARD16 alpha = opacity * 65535;
    CARD16 shade = light ? alpha : 0;
    xRenderColor color = { shade, shade, shade, alpha };

    if (!alpha || x + radius < 0 || y + radius < 0 ||
        x - radius >= EFFECT_SIZE || y - radius >= EFFECT_SIZE)
        return;
    for (int line = -radius; line <= radius; line++) {
        int outer = sqrt(radius * radius - line * line);
        int inner = radius - thickness;
        if (thickness && abs(line) < inner) {
            int cut = sqrt(inner * inner - line * line);
            rows[count++] = (xRectangle) { x - outer, y + line, outer - cut, 1 };
            rows[count++] = (xRectangle) { x + cut + 1, y + line, outer - cut, 1 };
        }
        else
            rows[count++] = (xRectangle) { x - outer, y + line, 2 * outer + 1, 1 };
    }
    CompositeRects(PictOpOver, picture, &color, count, rows);
}

static void
DrawEffect(TouchEffect *effect, WindowPtr window, CARD32 now)
{
    const int center = EFFECT_SIZE / 2;
    const double age = (CARD32) (now - effect->start);
    double opacity = SmoothStep(age / 95);
    if (!effect->down)
        opacity *= 1 - SmoothStep((CARD32) (now - effect->end) / (double) FADE_MS);

    if (effect->window_x != effect->x || effect->window_y != effect->y) {
        XID position[] = { effect->x - center, effect->y - center };
        ConfigureWindow(window, CWX | CWY, position, serverClient);
        effect->window_x = effect->x;
        effect->window_y = effect->y;
    }
    xRectangle whole = { 0, 0, EFFECT_SIZE, EFFECT_SIZE };
    xRenderColor clear = { 0 };
    CompositeRects(PictOpSrc, effect->picture, &clear, 1, &whole);

    for (int i = 0; i < effect->samples; i++) {
        int index = (effect->next_sample + TRAIL_LENGTH - effect->samples + i) % TRAIL_LENGTH;
        Sample *sample = &effect->trail[index];
        double life = 1 - SmoothStep((CARD32) (now - sample->time) / (double) TRAIL_MS);
        DrawDisk(effect->picture, center + sample->x - effect->x,
                 center + sample->y - effect->y, 3 + 5 * life, 0,
                 0.14 * opacity * life, TRUE);
    }

    int pulse = 14 + 10 * SmoothStep(age / 230);
    DrawDisk(effect->picture, center, center, pulse + 1, 4, 0.12 * opacity, FALSE);
    DrawDisk(effect->picture, center, center, pulse, 2, 0.24 * opacity, TRUE);
    DrawDisk(effect->picture, center, center, 8, 0, 0.09 * opacity, FALSE);
    DrawDisk(effect->picture, center, center, 7, 0, 0.25 * opacity, TRUE);
    if ((effect->hold || effect->hold_stopped) && touchHoldEnabled) {
        CARD32 held = (effect->hold ? now : effect->hold_stopped) - effect->start;
        double progress = min(1.0, held / (double) TOUCH_HOLD_MS);
        double ring_fade = effect->hold ? 1 :
            1 - SmoothStep((CARD32) (now - effect->hold_stopped) / 120.0);
        const double turn = 6.283185307179586;
        for (int i = 0; i < 46; i++) {
            double arc = min(1.0, max(0.0, progress * 46 - i));
            double angle = i * turn / 46;
            DrawDisk(effect->picture, center + 28 * sin(angle), center - 28 * cos(angle),
                     2, 0, 0.25 * opacity * arc * ring_fade, TRUE);
        }
    }
}

static CARD32
Animate(OsTimerPtr unused, CARD32 now, void *data)
{
    Bool active = FALSE;
    for (int i = 0; i < MAX_EFFECTS; i++) {
        TouchEffect *effect = &effects[i];
        if (!effect->window)
            continue;
        WindowPtr window = EffectWindow(effect);
        if (!window || (!effect->down && (CARD32) (now - effect->end) >= FADE_MS) ||
            !CompositorRunning(effect->screen)) {
            DestroyEffect(effect);
            continue;
        }
        DrawEffect(effect, window, now);
        active = TRUE;
    }
    return active ? FRAME_MS : 0;
}

void
TouchFeedbackEvent(DeviceIntPtr dev, const DeviceEvent *event)
{
    WindowPtr root;
    if (!touchFeedbackEnabled || !InputDevIsMaster(dev) ||
        dev->touch->mode != XIDirectTouch ||
        event->flags & (TOUCH_CLIENT_ID | TOUCH_REPLAYING) ||
        dixLookupWindow(&root, event->root, serverClient, DixReadAccess) != Success)
        return;

    ScreenPtr screen = root->drawable.pScreen;
    TouchEffect *effect = NULL, *empty = NULL;
    for (int i = 0; i < MAX_EFFECTS; i++) {
        TouchEffect *slot = &effects[i];
        if (!slot->window && !empty)
            empty = slot;
        if (slot->down && slot->id == event->touchid && slot->source == event->sourceid)
            effect = slot;
    }

    if (event->type == ET_TouchBegin) {
        XFixesSetTouchCursorHidden(dev, screen, TRUE);
        if (effect || !empty)
            return;
        effect = empty;
        Bool hold = !!(event->flags & TOUCH_POINTER_EMULATED);
        CARD32 now = GetTimeInMillis();
        for (int i = 0; i < MAX_EFFECTS; i++) {
            if (effects[i].down && effects[i].source == event->sourceid) {
                if (effects[i].hold) {
                    effects[i].hold = FALSE;
                    effects[i].hold_stopped = now;
                }
                hold = FALSE;
            }
        }
        *effect = (TouchEffect) { .id = event->touchid, .source = event->sourceid,
            .screen = screen, .x = event->root_x, .y = event->root_y,
            .start_x = event->root_x, .start_y = event->root_y,
            .start = now, .down = TRUE, .hold = hold };
        if (!CreateEffectWindow(effect)) {
            DestroyEffect(effect);
            return;
        }
        timer = TimerSet(timer, 0, FRAME_MS, Animate, NULL);
        return;
    }
    if (!effect)
        return;

    CARD32 now = GetTimeInMillis();
    if (event->type == ET_TouchEnd || screen != effect->screen) {
        effect->down = FALSE;
        effect->end = now;
        return;
    }

    int dx = event->root_x - effect->x;
    int dy = event->root_y - effect->y;
    if ((int64_t) dx * dx + (int64_t) dy * dy >= 36) {
        effect->trail[effect->next_sample] = (Sample) { effect->x, effect->y, now };
        effect->next_sample = (effect->next_sample + 1) % TRAIL_LENGTH;
        effect->samples = min(effect->samples + 1, TRAIL_LENGTH);
    }
    effect->x = event->root_x;
    effect->y = event->root_y;
    dx = effect->x - effect->start_x;
    dy = effect->y - effect->start_y;
    if (effect->hold && (int64_t) dx * dx + (int64_t) dy * dy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
        effect->hold = FALSE;
        effect->hold_stopped = now;
    }
}

void
TouchFeedbackPointer(DeviceIntPtr dev, const DeviceEvent *event)
{
    if (touchFeedbackEnabled && InputDevIsMaster(dev) &&
        !(event->flags & XIPointerEmulated) &&
        (event->type == ET_Motion || event->type == ET_ButtonPress) &&
        dev->spriteInfo && dev->spriteInfo->sprite) {
        ScreenPtr screen = dev->spriteInfo->sprite->hotPhys.pScreen;
        if (screen)
            XFixesSetTouchCursorHidden(dev, screen, FALSE);
    }
}

void
TouchFeedbackDetach(DeviceIntPtr dev)
{
    for (int i = 0; i < MAX_EFFECTS; i++) {
        if (effects[i].down && effects[i].source == dev->id) {
            effects[i].down = FALSE;
            effects[i].end = GetTimeInMillis();
        }
    }
}

void
TouchFeedbackReset(void)
{
    if (timer) {
        TimerFree(timer);
        timer = NULL;
    }
    for (int i = 0; i < MAX_EFFECTS; i++)
        DestroyEffect(&effects[i]);
}
