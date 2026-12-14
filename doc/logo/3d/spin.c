/* SPDX-License-Identifier: MIT
 *
 * The XPrism mark in 3D, spinning. Plain Xlib and GLX with fixed-function
 * OpenGL, so it runs on any X server with GLX, software rendering included.
 *
 *   cc -O2 -o spin spin.c -lGL -lX11 -lm
 *   ./spin                     a window; q or Escape quits
 *   ./spin --dump DIR N        write one turn as N frames DIR/frame-NNN.ppm
 *                              (for an animation), then exit
 *   ./spin --size 600          the window's width and height
 *
 * The model comes from make-model.py, which also writes it as an .obj.
 */

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/keysym.h>
#include <GL/gl.h>
#include <GL/glx.h>

#include "mark-geometry.h"

#define TURN_SECONDS 6.0
#define TILT_DEGREES 14.0

static double
now(void)
{
    struct timespec ts;

    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static void
perspective(double fovy, double aspect, double znear, double zfar)
{
    double f = znear * tan(fovy * M_PI / 360.0);

    glFrustum(-f * aspect, f * aspect, -f, f, znear, zfar);
}

/* the icon's background: a diagonal gradient from #161b3d to #05060f, and
 * a faint glow in the spectrum's colours behind the mark */
static void
draw_background(double angle)
{
    static const float spectrum[6][3] = {
        { 1.00, 0.23, 0.23 }, { 1.00, 0.54, 0.00 }, { 1.00, 0.83, 0.00 },
        { 0.13, 0.82, 0.48 }, { 0.12, 0.56, 1.00 }, { 0.54, 0.25, 0.99 },
    };

    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glOrtho(-1, 1, -1, 1, -1, 1);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();
    glDisable(GL_DEPTH_TEST);
    glDisable(GL_LIGHTING);
    glShadeModel(GL_SMOOTH);        /* the mark is drawn flat */

    glBegin(GL_QUADS);
    glColor3f(0.086, 0.106, 0.239);
    glVertex2f(-1, 1);
    glColor3f(0.051, 0.059, 0.141);
    glVertex2f(1, 1);
    glColor3f(0.020, 0.024, 0.059);
    glVertex2f(1, -1);
    glColor3f(0.051, 0.059, 0.141);
    glVertex2f(-1, -1);
    glEnd();

    /* the glow turns slowly with the mark, around its centre */
    glEnable(GL_BLEND);
    glBlendFunc(GL_SRC_ALPHA, GL_ONE);
    glBegin(GL_TRIANGLE_FAN);
    glColor4f(0.55, 0.45, 0.85, 0.22);
    glVertex2f(0, 0);
    for (int i = 0; i <= 60; i++) {
        double a = i * 2 * M_PI / 60 + angle * M_PI / 180 * 0.25;
        const float *c = spectrum[(i / 10) % 6];

        glColor4f(c[0], c[1], c[2], 0.0);
        glVertex2f(0.78 * cos(a), 0.78 * sin(a));
    }
    glEnd();
    glDisable(GL_BLEND);
}

static void
draw_mark(double angle, double aspect)
{
    static const GLfloat light_dir[] = { -0.35, 0.55, 1.0, 0.0 };
    static const GLfloat rim_dir[] = { 0.8, -0.2, -0.6, 0.0 };
    static const GLfloat key[] = { 0.72, 0.72, 0.72, 1 };
    static const GLfloat white[] = { 1, 1, 1, 1 };
    static const GLfloat soft[] = { 0.35, 0.35, 0.45, 1 };
    static const GLfloat ambient[] = { 0.33, 0.33, 0.37, 1 };
    static const GLfloat spec[] = { 0.22, 0.22, 0.22, 1 };

    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    perspective(32.0, aspect, 1.0, 20.0);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();

    /* lights fixed to the viewer */
    glLightfv(GL_LIGHT0, GL_POSITION, light_dir);
    glLightfv(GL_LIGHT0, GL_DIFFUSE, key);
    glLightfv(GL_LIGHT0, GL_SPECULAR, white);
    glLightfv(GL_LIGHT1, GL_POSITION, rim_dir);
    glLightfv(GL_LIGHT1, GL_DIFFUSE, soft);
    glLightModelfv(GL_LIGHT_MODEL_AMBIENT, ambient);

    glTranslatef(0, 0, -6.2);
    glRotatef(TILT_DEGREES * sin(angle * M_PI / 180), 1, 0, 0);
    glRotatef(angle, 0, 1, 0);

    glEnable(GL_DEPTH_TEST);
    glEnable(GL_LIGHTING);
    glEnable(GL_LIGHT0);
    glEnable(GL_LIGHT1);
    glEnable(GL_NORMALIZE);
    glEnable(GL_COLOR_MATERIAL);
    glColorMaterial(GL_FRONT_AND_BACK, GL_AMBIENT_AND_DIFFUSE);
    glMaterialfv(GL_FRONT_AND_BACK, GL_SPECULAR, spec);
    glMaterialf(GL_FRONT_AND_BACK, GL_SHININESS, 64.0);
    glShadeModel(GL_FLAT);

    glBegin(GL_TRIANGLES);
    for (int i = 0; i < MARK_TRIANGLES * 3; i++) {
        const float *v = mark_vertices[i];

        glNormal3f(v[3], v[4], v[5]);
        glColor3f(v[6], v[7], v[8]);
        glVertex3f(v[0], v[1], v[2]);
    }
    glEnd();
}

static void
draw(double angle, int width, int height)
{
    glViewport(0, 0, width, height);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    draw_background(angle);
    draw_mark(angle, (double) width / height);
}

static int
write_frame(const char *dir, int index, int width, int height)
{
    size_t row = (size_t) width * 3;
    unsigned char *pixels = malloc(row * height);
    char path[4096];
    FILE *f;

    if (!pixels)
        return -1;
    glPixelStorei(GL_PACK_ALIGNMENT, 1);
    glReadPixels(0, 0, width, height, GL_RGB, GL_UNSIGNED_BYTE, pixels);
    snprintf(path, sizeof(path), "%s/frame-%03d.ppm", dir, index);
    f = fopen(path, "wb");
    if (!f) {
        perror(path);
        free(pixels);
        return -1;
    }
    fprintf(f, "P6\n%d %d\n255\n", width, height);
    for (int y = height - 1; y >= 0; y--)   /* GL's rows start at the bottom */
        fwrite(pixels + row * y, 1, row, f);
    fclose(f);
    free(pixels);
    return 0;
}

int
main(int argc, char **argv)
{
    const char *dump_dir = NULL;
    int dump_frames = 0, size = 480;

    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--dump") && i + 2 < argc) {
            dump_dir = argv[++i];
            dump_frames = atoi(argv[++i]);
        } else if (!strcmp(argv[i], "--size") && i + 1 < argc) {
            size = atoi(argv[++i]);
        } else {
            fprintf(stderr, "usage: %s [--size N] [--dump DIR FRAMES]\n", argv[0]);
            return 2;
        }
    }
    if (size < 64 || size > 4096 || (dump_dir && dump_frames < 1)) {
        fprintf(stderr, "%s: bad size or frame count\n", argv[0]);
        return 2;
    }

    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        fprintf(stderr, "%s: cannot open display\n", argv[0]);
        return 1;
    }

    /* multisampled if the server offers it */
    int attrs_ms[] = { GLX_RGBA, GLX_DOUBLEBUFFER, GLX_DEPTH_SIZE, 16,
                       GLX_RED_SIZE, 8, GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8,
                       GLX_SAMPLE_BUFFERS, 1, GLX_SAMPLES, 4, None };
    int attrs[] = { GLX_RGBA, GLX_DOUBLEBUFFER, GLX_DEPTH_SIZE, 16,
                    GLX_RED_SIZE, 8, GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, None };
    XVisualInfo *vi = glXChooseVisual(dpy, DefaultScreen(dpy), attrs_ms);
    if (!vi)
        vi = glXChooseVisual(dpy, DefaultScreen(dpy), attrs);
    if (!vi) {
        fprintf(stderr, "%s: no RGB double-buffered GLX visual\n", argv[0]);
        return 1;
    }

    Window root = RootWindow(dpy, vi->screen);
    XSetWindowAttributes swa = {
        .colormap = XCreateColormap(dpy, root, vi->visual, AllocNone),
        .event_mask = ExposureMask | KeyPressMask | StructureNotifyMask,
    };
    Window win = XCreateWindow(dpy, root, 0, 0, size, size, 0, vi->depth,
                               InputOutput, vi->visual,
                               CWColormap | CWEventMask, &swa);
    XStoreName(dpy, win, "XPrism logo (3D)");
    XClassHint class_hint = { .res_name = "spin", .res_class = "XPrismLogo" };
    XSetClassHint(dpy, win, &class_hint);
    Atom wm_delete = XInternAtom(dpy, "WM_DELETE_WINDOW", False);
    XSetWMProtocols(dpy, win, &wm_delete, 1);

    GLXContext ctx = glXCreateContext(dpy, vi, NULL, True);
    if (!ctx) {
        fprintf(stderr, "%s: cannot create a GLX context\n", argv[0]);
        return 1;
    }
    XMapWindow(dpy, win);
    glXMakeCurrent(dpy, win, ctx);
    if (glXGetCurrentContext() && strstr((const char *) glGetString(GL_EXTENSIONS) ?
                                         (const char *) glGetString(GL_EXTENSIONS) : "",
                                         "GL_ARB_multisample"))
        glEnable(0x809D /* GL_MULTISAMPLE */);

    /* sync to the display where the driver can */
    typedef int (*swap_interval_fn)(int);
    swap_interval_fn swap_interval = (swap_interval_fn)
        glXGetProcAddressARB((const GLubyte *) "glXSwapIntervalMESA");
    if (!swap_interval)
        swap_interval = (swap_interval_fn)
            glXGetProcAddressARB((const GLubyte *) "glXSwapIntervalSGI");
    if (swap_interval)
        swap_interval(1);

    int width = size, height = size;

    if (dump_dir) {
        /* wait until the window is mapped, so that the frames are drawn */
        XEvent ev;
        do
            XNextEvent(dpy, &ev);
        while (ev.type != Expose);
        for (int i = 0; i < dump_frames; i++) {
            draw(360.0 * i / dump_frames, width, height);
            glFinish();
            if (write_frame(dump_dir, i, width, height))
                return 1;
            glXSwapBuffers(dpy, win);
        }
        return 0;
    }

    double start = now(), last = 0;

    for (;;) {
        while (XPending(dpy)) {
            XEvent ev;

            XNextEvent(dpy, &ev);
            if (ev.type == ConfigureNotify) {
                width = ev.xconfigure.width;
                height = ev.xconfigure.height;
            } else if (ev.type == KeyPress) {
                KeySym key = XLookupKeysym(&ev.xkey, 0);

                if (key == XK_Escape || key == XK_q)
                    goto out;
            } else if (ev.type == ClientMessage &&
                       (Atom) ev.xclient.data.l[0] == wm_delete) {
                goto out;
            }
        }

        double t = now() - start;
        draw(fmod(t / TURN_SECONDS, 1.0) * 360.0, width, height);
        glXSwapBuffers(dpy, win);

        /* without a swap interval, don't spin faster than about 60 Hz */
        if (!swap_interval) {
            double wait = 1.0 / 60 - (now() - last);

            if (wait > 0) {
                struct timespec ts = { 0, (long) (wait * 1e9) };
                nanosleep(&ts, NULL);
            }
        }
        last = now();
    }
out:
    glXMakeCurrent(dpy, None, NULL);
    glXDestroyContext(dpy, ctx);
    XDestroyWindow(dpy, win);
    XCloseDisplay(dpy);
    return 0;
}
