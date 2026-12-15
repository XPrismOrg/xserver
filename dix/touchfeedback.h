/* SPDX-License-Identifier: MIT */
#ifndef XPRISM_TOUCHFEEDBACK_H
#define XPRISM_TOUCHFEEDBACK_H

#include "dix/input_priv.h"

#define TOUCH_HOLD_MS 700
#define TOUCH_SLOP_PX 12

extern Bool touchFeedbackEnabled;
extern Bool touchHoldEnabled;

void TouchFeedbackEvent(DeviceIntPtr dev, const DeviceEvent *event);
void TouchFeedbackPointer(DeviceIntPtr dev, const DeviceEvent *event);
/** @p dev leaves its master, which no longer hears when its touches end */
void TouchFeedbackDetach(DeviceIntPtr dev);
void TouchFeedbackReset(void);
void XFixesSetTouchCursorHidden(DeviceIntPtr dev, ScreenPtr screen, Bool hidden);

#endif
