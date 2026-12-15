/*
 * Copyright © 2009 Intel Corporation
 * Copyright © 1998 Keith Packard
 *
 * Permission is hereby granted, free of charge, to any person obtaining a
 * copy of this software and associated documentation files (the "Software"),
 * to deal in the Software without restriction, including without limitation
 * the rights to use, copy, modify, merge, publish, distribute, sublicense,
 * and/or sell copies of the Software, and to permit persons to whom the
 * Software is furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice (including the next
 * paragraph) shall be included in all copies or substantial portions of the
 * Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
 * THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
 * FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
 * IN THE SOFTWARE.
 *
 * Authors:
 *    Zhigang Gong <zhigang.gong@gmail.com>
 *
 */

#ifndef __GLAMOR_DEBUG_H__
#define __GLAMOR_DEBUG_H__

#define GLAMOR_DEBUG_NONE                     0
#define GLAMOR_DEBUG_UNIMPL                   0
#define GLAMOR_DEBUG_FALLBACK                 1
#define GLAMOR_DEBUG_TEXTURE_DOWNLOAD         2
#define GLAMOR_DEBUG_TEXTURE_DYNAMIC_UPLOAD   3

/* The variable arguments of these macros are a printf format and its
 * arguments. The format is not a parameter of its own: ISO C needs at least
 * one argument for the "...", and many messages are a format alone. */

#define GLAMOR_PANIC(...)				\
  do {							\
    LogMessageVerb(X_NONE, 0, "Glamor Fatal Error"	\
		   " at %32s line %d: ",		\
		   __func__, __LINE__);			\
    LogMessageVerb(X_NONE, 0, __VA_ARGS__);		\
    LogMessageVerb(X_NONE, 0, "\n");			\
    exit(1);                                            \
  } while(0)

#define glamor_debug_output(_level_, ...)		\
  do {							\
    if (glamor_debug_level >= (_level_)) {		\
      LogMessageVerb(X_NONE, 0, "%32s:\t", __func__);	\
      LogMessageVerb(X_NONE, 0, __VA_ARGS__);		\
    }							\
  } while(0)

#define glamor_fallback(...)				\
  glamor_debug_output(GLAMOR_DEBUG_FALLBACK, __VA_ARGS__)

#define DEBUGF(...)  do {} while(0)
//#define DEBUGF(...) ErrorF(__VA_ARGS__)
#define DEBUGRegionPrint(x) do {} while (0)
//#define DEBUGRegionPrint RegionPrint

#endif
